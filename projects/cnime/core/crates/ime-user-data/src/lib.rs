#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

use aws_lc_rs::digest::{SHA384, digest};
use ime_context::{ContextFeaturesV2, semantic_token_suffixes};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

const MAGIC: &[u8; 8] = b"CNIMEUD1";
const VERSION: u32 = 4;
const MIN_READABLE_VERSION: u32 = 1;
const MAX_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
const SYNC_CHUNK_MAGIC: &[u8; 8] = b"CNIMEUDK";
pub const MAX_SYNC_CHUNK_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_TOMBSTONES: usize = 4_096;
pub const MAX_USER_TERMS: usize = 100_000;
pub const MAX_LEARNED_CANDIDATES: usize = 1_000_000;
pub const MAX_TERM_CHARS: usize = 32;
pub const MAX_PINYIN_BYTES: usize = 96;
pub const MAX_PINYIN_SYLLABLES: usize = 16;
pub const MAX_SOURCE_ID_BYTES: usize = 64;
pub const MAX_SELECTION_COUNT: u32 = 65_535;
pub const MAX_MANUAL_ADJUSTMENT: i16 = 100;
pub const MAX_CONTEXTUAL_ENTRIES: usize = 100_000;
pub const MAX_NEW_TERM_EVIDENCE: usize = 50_000;
pub const MAX_NEXT_WORD_PAIRS: usize = 4_096;
const NEXT_WORD_MAX_CHARS: usize = 8;
const NEXT_WORD_HALF_LIFE_DAYS: f32 = 30.0;
const NEXT_WORD_MAX_BOOST: f32 = 3.5;
const MAX_CONTEXT_CHARS: usize = 512;
const CONTEXTUAL_LEARNING_RATE: f32 = 0.25;
const CONTEXTUAL_MAX_ABS_WEIGHT: f32 = 1.5;
const CONTEXTUAL_HALF_LIFE_DAYS: f32 = 30.0;
const GLOBAL_CANDIDATE_HALF_LIFE_DAYS: f32 = 90.0;
const GLOBAL_CANDIDATE_MIN_SELECTIONS: u32 = 2;
const GLOBAL_CANDIDATE_MAX_BOOST: f32 = 0.75;
const CHOICE_HALF_LIFE_DAYS: f32 = 90.0;
const GLOBAL_DOMAIN_HALF_LIFE_DAYS: f32 = 180.0;
const GLOBAL_DOMAIN_LEARNING_RATE: f32 = 0.15;
const GLOBAL_DOMAIN_MAX_BOOST: f32 = 0.9;
const GLOBAL_DOMAIN_MIN_UPDATES: u32 = 3;
const CONTEXT_DOMAIN_MAX_BOOST: f32 = 0.6;
const CONTEXT_SURFACE_MAX_BOOST: f32 = 0.7;
const CONTEXT_SURFACE_WINDOW_CHARS: usize = 4;
const NEW_TERM_MIN_OBSERVATIONS: u16 = 3;
const NEW_TERM_MIN_DISTINCT_CONTEXTS: u32 = 2;
const NEW_TERM_MAX_CHARS: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TermOrigin {
    Explicit,
    Learned,
    Imported,
}

/// Derives the deterministic 8-byte CRDT node short ID from a device ID (`SHA-384(device_id)[0..8]`).
#[must_use]
pub fn derive_node_id(device_id: &[u8]) -> [u8; 8] {
    let out = digest(&SHA384, device_id);
    out.as_ref()[..8].try_into().expect("SHA-384 slice is 8 bytes")
}

fn encode_node_id_hex(node_id: &[u8; 8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(16);
    for &b in node_id {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_node_id_hex(hex: &str) -> Result<[u8; 8], String> {
    if hex.len() != 16 {
        return Err("invalid node_id hex length".to_owned());
    }
    let bytes = hex.as_bytes();
    let mut out = [0_u8; 8];
    for i in 0..8 {
        let hi = (bytes[i * 2] as char)
            .to_digit(16)
            .ok_or_else(|| "invalid hex in node_id".to_owned())?;
        let lo = (bytes[i * 2 + 1] as char)
            .to_digit(16)
            .ok_or_else(|| "invalid hex in node_id".to_owned())?;
        out[i] = ((hi << 4) | lo) as u8;
    }
    Ok(out)
}

mod hex_node_id {
    use super::{decode_node_id_hex, encode_node_id_hex};
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(val: &[u8; 8], ser: S) -> Result<S::Ok, S::Error> {
        ser.serialize_str(&encode_node_id_hex(val))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<[u8; 8], D::Error> {
        let s = String::deserialize(de)?;
        decode_node_id_hex(&s).map_err(de::Error::custom)
    }
}

/// Per-device G-Counter vector (`node_id -> count`) converging cleanly via elementwise max and
/// saturated sum.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GCounter(BTreeMap<[u8; 8], u32>);

impl GCounter {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn increment(&mut self, node_id: [u8; 8], cap: u32) -> u32 {
        let entry = self.0.entry(node_id).or_insert(0);
        *entry = entry.saturating_add(1).min(cap);
        self.total(cap)
    }

    pub fn set_legacy_if_empty(&mut self, legacy_count: u32) {
        if self.0.is_empty() && legacy_count > 0 {
            self.0.insert([0_u8; 8], legacy_count);
        }
    }

    pub fn rekey_zero_node(&mut self, node_id: [u8; 8], cap: u32) {
        if node_id == [0_u8; 8] {
            return;
        }
        if let Some(legacy) = self.0.remove(&[0_u8; 8]) {
            let slot = self.0.entry(node_id).or_insert(0);
            *slot = slot.saturating_add(legacy).min(cap);
        }
    }

    pub fn merge(&mut self, other: &Self, cap: u32) {
        for (&node, &count) in &other.0 {
            let slot = self.0.entry(node).or_insert(0);
            *slot = (*slot).max(count).min(cap);
        }
    }

    #[must_use]
    pub fn total(&self, cap: u32) -> u32 {
        self.0
            .values()
            .fold(0_u32, |acc, &v| acc.saturating_add(v))
            .min(cap)
    }
}

impl Serialize for GCounter {
    fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = ser.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            map.serialize_entry(&encode_node_id_hex(k), v)?;
        }
        map.end()
    }
}

const MAX_GCOUNTER_NODES: usize = 256;
const MAX_SOURCE_REVOCATIONS: usize = 1_024;

impl<'de> Deserialize<'de> for GCounter {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        use serde::de::{self, MapAccess, Visitor};
        struct GCounterVisitor;
        impl<'de> Visitor<'de> for GCounterVisitor {
            type Value = GCounter;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "a hex-keyed G-Counter map")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut inner = BTreeMap::new();
                while let Some((k, v)) = access.next_entry::<String, u32>()? {
                    if inner.len() >= MAX_GCOUNTER_NODES {
                        return Err(de::Error::custom("G-Counter exceeds max device entries"));
                    }
                    let key = decode_node_id_hex(&k).map_err(de::Error::custom)?;
                    inner.insert(key, v.min(MAX_SELECTION_COUNT));
                }
                Ok(GCounter(inner))
            }
        }
        de.deserialize_map(GCounterVisitor)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManualAdjustmentVersion {
    pub seq: u64,
    #[serde(with = "hex_node_id")]
    pub node_id: [u8; 8],
}

impl ManualAdjustmentVersion {
    fn cmp_key(self) -> (u64, [u8; 8]) {
        (self.seq, self.node_id)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TombstoneEntry {
    pub entry_id: u64,
    pub deleted_at_bucket: u32,
    #[serde(default)]
    pub deleted_ver: ManualAdjustmentVersion,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceRevocationEntry {
    source_id: String,
    ver: ManualAdjustmentVersion,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserTerm {
    pub entry_id: u64,
    pub text: String,
    pub pinyin: String,
    pub origin: TermOrigin,
    pub source_id: Option<String>,
    pub selection_count: u32,
    pub last_used_bucket: u32,
    pub manual_adjustment: i16,
    #[serde(default, skip_serializing_if = "GCounter::is_empty")]
    pub selection_counts: GCounter,
    #[serde(default)]
    pub manual_adjustment_ver: ManualAdjustmentVersion,
    #[serde(default)]
    pub life_ver: ManualAdjustmentVersion,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TermInput {
    pub text: String,
    pub pinyin: String,
}

impl TermInput {
    #[must_use]
    pub fn new(text: impl Into<String>, pinyin: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            pinyin: pinyin.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RankedUserTerm {
    pub entry: UserTerm,
    pub score: f32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LearnedCandidate {
    stable_id: u64,
    selection_count: u32,
    last_used_bucket: u32,
    manual_adjustment: i16,
    #[serde(default, skip_serializing_if = "GCounter::is_empty")]
    selection_counts: GCounter,
    #[serde(default)]
    manual_adjustment_ver: ManualAdjustmentVersion,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextualEntry {
    key: u64,
    weight: f32,
    last_used_bucket: u32,
    updates: u32,
    #[serde(default, skip_serializing_if = "GCounter::is_empty")]
    update_counts: GCounter,
    #[serde(default)]
    weight_ver: ManualAdjustmentVersion,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewTermEvidence {
    key: u64,
    text: String,
    pinyin: String,
    observations: u16,
    context_mask: u64,
    last_used_bucket: u32,
    #[serde(default, skip_serializing_if = "GCounter::is_empty")]
    observation_counts: GCounter,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NextWordPairEntry {
    pub key: u64,
    pub prev_word: String,
    pub next_word: String,
    pub selection_count: u32,
    #[serde(default, skip_serializing_if = "GCounter::is_empty")]
    pub counts: GCounter,
    pub last_used_bucket: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    schema_version: u32,
    learning_enabled: bool,
    #[serde(default, with = "hex_node_id")]
    node_id: [u8; 8],
    #[serde(default)]
    clear_epoch: u64,
    #[serde(default)]
    clear_all_epoch: u64,
    #[serde(default)]
    tombstones: Vec<TombstoneEntry>,
    #[serde(default)]
    source_revocations: Vec<SourceRevocationEntry>,
    terms: Vec<UserTerm>,
    learned_candidates: Vec<LearnedCandidate>,
    #[serde(default)]
    contextual_entries: Vec<ContextualEntry>,
    #[serde(default)]
    new_term_evidence: Vec<NewTermEvidence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    next_word_pairs: Vec<NextWordPairEntry>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UserData {
    learning_enabled: bool,
    node_id: [u8; 8],
    clear_epoch: u64,
    clear_all_epoch: u64,
    tombstones: BTreeMap<u64, TombstoneEntry>,
    source_revocations: BTreeMap<String, ManualAdjustmentVersion>,
    terms: BTreeMap<u64, UserTerm>,
    pinyin_index: BTreeMap<String, Vec<u64>>,
    t9_digits_index: BTreeMap<String, Vec<u64>>,
    t9_jianpin_index: BTreeMap<String, Vec<u64>>,
    learned_candidates: BTreeMap<u64, LearnedCandidate>,
    contextual_entries: BTreeMap<u64, ContextualEntry>,
    new_term_evidence: BTreeMap<u64, NewTermEvidence>,
    next_word_pairs: BTreeMap<u64, NextWordPairEntry>,
    next_word_prev_index: BTreeMap<String, Vec<u64>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SyncDigest {
    pub clear_epoch: u64,
    pub clear_all_epoch: u64,
    pub max_bucket: u32,
    pub term_count: usize,
    pub learned_count: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SyncChunk {
    clear_epoch: u64,
    #[serde(default)]
    clear_all_epoch: u64,
    chunk_index: u32,
    total_chunks: u32,
    #[serde(default)]
    tombstones: Vec<TombstoneEntry>,
    #[serde(default)]
    source_revocations: Vec<SourceRevocationEntry>,
    #[serde(default)]
    terms: Vec<UserTerm>,
    #[serde(default)]
    learned_candidates: Vec<LearnedCandidate>,
    #[serde(default)]
    contextual_entries: Vec<ContextualEntry>,
    #[serde(default)]
    new_term_evidence: Vec<NewTermEvidence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    next_word_pairs: Vec<NextWordPairEntry>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LearningOutcome {
    Updated,
    SuppressedPrivate,
    SuppressedDisabled,
    UnknownEntry,
}

impl Default for UserData {
    fn default() -> Self {
        Self {
            learning_enabled: true,
            node_id: [0_u8; 8],
            clear_epoch: 0,
            clear_all_epoch: 0,
            tombstones: BTreeMap::new(),
            source_revocations: BTreeMap::new(),
            terms: BTreeMap::new(),
            pinyin_index: BTreeMap::new(),
            t9_digits_index: BTreeMap::new(),
            t9_jianpin_index: BTreeMap::new(),
            learned_candidates: BTreeMap::new(),
            contextual_entries: BTreeMap::new(),
            new_term_evidence: BTreeMap::new(),
            next_word_pairs: BTreeMap::new(),
            next_word_prev_index: BTreeMap::new(),
        }
    }
}

impl UserData {
    #[must_use]
    pub const fn learning_enabled(&self) -> bool {
        self.learning_enabled
    }

    #[must_use]
    pub const fn node_id(&self) -> [u8; 8] {
        self.node_id
    }

    #[must_use]
    pub const fn clear_epoch(&self) -> u64 {
        self.clear_epoch
    }

    pub fn set_node_id(&mut self, node_id: [u8; 8]) {
        let was_zero = self.node_id == [0_u8; 8];
        self.node_id = node_id;
        // Only migrate legacy [0; 8] counts once when transitioning from an uninitialized/v3 node ID.
        if !was_zero || node_id == [0_u8; 8] {
            return;
        }
        for term in self.terms.values_mut() {
            term.selection_counts.rekey_zero_node(node_id, MAX_SELECTION_COUNT);
            term.selection_count = term.selection_counts.total(MAX_SELECTION_COUNT).max(term.selection_count);
            if term.manual_adjustment_ver.node_id == [0_u8; 8] && term.manual_adjustment != 0 {
                term.manual_adjustment_ver.node_id = node_id;
            }
            if term.life_ver.node_id == [0_u8; 8] && term.life_ver.seq > 0 {
                term.life_ver.node_id = node_id;
            }
        }
        for cand in self.learned_candidates.values_mut() {
            cand.selection_counts.rekey_zero_node(node_id, MAX_SELECTION_COUNT);
            cand.selection_count = cand.selection_counts.total(MAX_SELECTION_COUNT).max(cand.selection_count);
            if cand.manual_adjustment_ver.node_id == [0_u8; 8] && cand.manual_adjustment != 0 {
                cand.manual_adjustment_ver.node_id = node_id;
            }
        }
        for entry in self.contextual_entries.values_mut() {
            entry.update_counts.rekey_zero_node(node_id, MAX_SELECTION_COUNT);
            entry.updates = entry.update_counts.total(MAX_SELECTION_COUNT).max(entry.updates);
            if entry.weight_ver.node_id == [0_u8; 8] && entry.weight_ver.seq > 0 {
                entry.weight_ver.node_id = node_id;
            }
        }
        for ev in self.new_term_evidence.values_mut() {
            ev.observation_counts.rekey_zero_node(node_id, u32::from(u16::MAX));
            let total = u16::try_from(ev.observation_counts.total(u32::from(u16::MAX))).unwrap_or(u16::MAX);
            ev.observations = total.max(ev.observations);
        }
        for pair in self.next_word_pairs.values_mut() {
            pair.counts.rekey_zero_node(node_id, MAX_SELECTION_COUNT);
            pair.selection_count = pair
                .counts
                .total(MAX_SELECTION_COUNT)
                .max(pair.selection_count);
        }
    }

    pub fn set_learning_enabled(&mut self, enabled: bool) {
        self.learning_enabled = enabled;
    }

    /// A disabled-learning view still contains user-authored and imported words.
    /// Build this off the decode path; toggling learning never deletes stored data.
    #[must_use]
    pub fn manual_dictionary_snapshot(&self) -> Self {
        let mut view = Self {
            learning_enabled: false,
            node_id: self.node_id,
            clear_epoch: self.clear_epoch,
            clear_all_epoch: self.clear_all_epoch,
            tombstones: self.tombstones.clone(),
            source_revocations: self.source_revocations.clone(),
            terms: self
                .terms
                .iter()
                .filter(|(_, term)| term.origin != TermOrigin::Learned)
                .map(|(id, term)| (*id, term.clone()))
                .collect(),
            pinyin_index: BTreeMap::new(),
            t9_digits_index: BTreeMap::new(),
            t9_jianpin_index: BTreeMap::new(),
            learned_candidates: BTreeMap::new(),
            contextual_entries: BTreeMap::new(),
            new_term_evidence: BTreeMap::new(),
            next_word_pairs: BTreeMap::new(),
            next_word_prev_index: BTreeMap::new(),
        };
        view.rebuild_pinyin_index();
        view
    }

    /// Restore only learning, preserving manual dictionary edits and the current switch.
    pub fn restore_learning_from(&mut self, checkpoint: &Self) {
        self.learned_candidates = checkpoint.learned_candidates.clone();
        self.contextual_entries = checkpoint.contextual_entries.clone();
        self.new_term_evidence = checkpoint.new_term_evidence.clone();
        self.next_word_pairs = checkpoint.next_word_pairs.clone();
        self.rebuild_next_word_index();
        self.terms
            .retain(|_, term| term.origin != TermOrigin::Learned);
        for (id, term) in &checkpoint.terms {
            if term.origin == TermOrigin::Learned
                && !self
                    .terms
                    .values()
                    .any(|current| current.text == term.text && current.pinyin == term.pinyin)
            {
                if self.terms.len() == MAX_USER_TERMS {
                    break;
                }
                self.terms.insert(*id, term.clone());
            }
        }
        self.rebuild_pinyin_index();
    }

    #[must_use]
    pub fn term_count(&self) -> usize {
        self.terms.len()
    }

    #[must_use]
    pub fn learned_candidate_count(&self) -> usize {
        self.learned_candidates.len()
    }

    #[must_use]
    pub fn contextual_entry_count(&self) -> usize {
        self.contextual_entries.len()
    }

    #[must_use]
    pub fn new_term_evidence_count(&self) -> usize {
        self.new_term_evidence.len()
    }

    pub fn add_explicit(&mut self, input: TermInput) -> io::Result<u64> {
        let (text, pinyin) = validate_term_input(input)?;
        let entry_id = stable_entry_id("explicit", "", &text, &pinyin);
        let prev_tomb_seq = self
            .tombstones
            .remove(&entry_id)
            .map_or(0, |t| t.deleted_ver.seq.max(u64::from(t.deleted_at_bucket > 0)));
        let prev_term_seq = self.terms.get(&entry_id).map_or(0, |t| t.life_ver.seq);
        let life_ver = ManualAdjustmentVersion {
            seq: prev_tomb_seq.max(prev_term_seq).saturating_add(1),
            node_id: self.node_id,
        };
        self.insert_term(UserTerm {
            entry_id,
            text,
            pinyin,
            origin: TermOrigin::Explicit,
            source_id: None,
            selection_count: 0,
            last_used_bucket: 0,
            manual_adjustment: 0,
            selection_counts: GCounter::default(),
            manual_adjustment_ver: ManualAdjustmentVersion::default(),
            life_ver,
        })?;
        Ok(entry_id)
    }

    pub fn replace_import_source(
        &mut self,
        source_id: &str,
        inputs: Vec<TermInput>,
    ) -> io::Result<usize> {
        validate_source_id(source_id)?;
        if inputs.len() > MAX_USER_TERMS {
            return Err(input_error("import exceeds term count limit"));
        }
        let retained = self
            .terms
            .values()
            .filter(|entry| entry.source_id.as_deref() != Some(source_id))
            .count();
        let mut parsed_inputs = Vec::with_capacity(inputs.len());
        let mut ids = BTreeSet::new();
        for input in inputs {
            let (text, pinyin) = validate_term_input(input)?;
            let entry_id = stable_entry_id("imported", source_id, &text, &pinyin);
            if ids.insert(entry_id) {
                parsed_inputs.push((entry_id, text, pinyin));
            }
        }
        if retained + parsed_inputs.len() > MAX_USER_TERMS {
            return Err(input_error("user term store exceeds limit"));
        }
        self.revoke_source(source_id);
        let src_rev_seq = self
            .source_revocations
            .get(source_id)
            .map_or(0, |v| v.seq);
        for (entry_id, text, pinyin) in parsed_inputs {
            let prev_tomb_seq = self
                .tombstones
                .remove(&entry_id)
                .map_or(0, |t| t.deleted_ver.seq.max(u64::from(t.deleted_at_bucket > 0)));
            let life_ver = ManualAdjustmentVersion {
                seq: prev_tomb_seq.max(src_rev_seq).saturating_add(1),
                node_id: self.node_id,
            };
            self.insert_term(UserTerm {
                entry_id,
                text,
                pinyin,
                origin: TermOrigin::Imported,
                source_id: Some(source_id.to_owned()),
                selection_count: 0,
                last_used_bucket: 0,
                manual_adjustment: 0,
                selection_counts: GCounter::default(),
                manual_adjustment_ver: ManualAdjustmentVersion::default(),
                life_ver,
            })?;
        }
        Ok(ids.len())
    }

    pub fn revoke_source(&mut self, source_id: &str) -> usize {
        let mut removed_count = 0_usize;
        let mut max_seq = self.source_revocations.get(source_id).map_or(0, |v| v.seq);
        let removed_entries: Vec<(u64, UserTerm)> = self
            .terms
            .iter()
            .filter(|(_, entry)| entry.source_id.as_deref() == Some(source_id))
            .map(|(&id, entry)| (id, entry.clone()))
            .collect();
        for (id, entry) in removed_entries {
            self.terms.remove(&id);
            removed_count += 1;
            max_seq = max_seq.max(entry.life_ver.seq);
            self.record_tombstone_for_term(id, entry.last_used_bucket, entry.life_ver.seq, 0);
        }
        if removed_count > 0 || self.source_revocations.contains_key(source_id) {
            self.source_revocations.insert(
                source_id.to_owned(),
                ManualAdjustmentVersion {
                    seq: max_seq.saturating_add(1),
                    node_id: self.node_id,
                },
            );
            self.prune_source_revocations();
        }
        self.prune_tombstones();
        self.rebuild_pinyin_index();
        removed_count
    }

    fn record_tombstone_for_term(
        &mut self,
        entry_id: u64,
        existing_bucket: u32,
        existing_life_seq: u64,
        explicit_bucket: u32,
    ) {
        let prev = self.tombstones.get(&entry_id).copied();
        let prev_seq = prev.map_or(0, |t| t.deleted_ver.seq);
        let prev_bucket = prev.map_or(0, |t| t.deleted_at_bucket);
        let del_bucket = existing_bucket.max(explicit_bucket).max(prev_bucket).max(1);
        let next_ver = ManualAdjustmentVersion {
            seq: existing_life_seq.max(prev_seq).saturating_add(1),
            node_id: self.node_id,
        };
        self.tombstones.insert(
            entry_id,
            TombstoneEntry {
                entry_id,
                deleted_at_bucket: del_bucket,
                deleted_ver: next_ver,
            },
        );
    }

    pub fn remove_term(&mut self, entry_id: u64) -> bool {
        let Some(existing) = self.terms.remove(&entry_id) else {
            return false;
        };
        self.new_term_evidence.remove(&entry_id);
        self.record_tombstone_for_term(entry_id, existing.last_used_bucket, existing.life_ver.seq, 0);
        self.prune_tombstones();
        self.rebuild_pinyin_index();
        true
    }

    pub fn remove_term_at(&mut self, entry_id: u64, bucket: u32) -> bool {
        let Some(existing) = self.terms.remove(&entry_id) else {
            return false;
        };
        self.new_term_evidence.remove(&entry_id);
        self.record_tombstone_for_term(
            entry_id,
            existing.last_used_bucket,
            existing.life_ver.seq,
            bucket,
        );
        self.prune_tombstones();
        self.rebuild_pinyin_index();
        true
    }

    pub fn adjust_term(&mut self, entry_id: u64, adjustment: i16) -> io::Result<()> {
        if adjustment.unsigned_abs() > MAX_MANUAL_ADJUSTMENT as u16 {
            return Err(input_error("manual adjustment exceeds limit"));
        }
        let entry = self
            .terms
            .get_mut(&entry_id)
            .ok_or_else(|| input_error("unknown user term"))?;
        entry.manual_adjustment = adjustment;
        entry.manual_adjustment_ver = ManualAdjustmentVersion {
            seq: entry.manual_adjustment_ver.seq.saturating_add(1),
            node_id: self.node_id,
        };
        Ok(())
    }

    pub fn adjust_candidate(&mut self, stable_id: u64, adjustment: i16) -> io::Result<()> {
        if stable_id == 0 || adjustment.unsigned_abs() > MAX_MANUAL_ADJUSTMENT as u16 {
            return Err(input_error("invalid stable ID or adjustment"));
        }
        let entry = self
            .learned_candidates
            .entry(stable_id)
            .or_insert(LearnedCandidate {
                stable_id,
                selection_count: 0,
                last_used_bucket: 0,
                manual_adjustment: 0,
                selection_counts: GCounter::default(),
                manual_adjustment_ver: ManualAdjustmentVersion::default(),
            });
        entry.manual_adjustment = adjustment;
        entry.manual_adjustment_ver = ManualAdjustmentVersion {
            seq: entry.manual_adjustment_ver.seq.saturating_add(1),
            node_id: self.node_id,
        };
        self.prune_learned();
        Ok(())
    }

    pub fn record_term_selection(
        &mut self,
        entry_id: u64,
        time_bucket: u32,
        private: bool,
    ) -> LearningOutcome {
        if private {
            return LearningOutcome::SuppressedPrivate;
        }
        if !self.learning_enabled {
            return LearningOutcome::SuppressedDisabled;
        }
        let Some(entry) = self.terms.get_mut(&entry_id) else {
            return LearningOutcome::UnknownEntry;
        };
        entry
            .selection_counts
            .set_legacy_if_empty(entry.selection_count);
        entry.selection_count = entry
            .selection_counts
            .increment(self.node_id, MAX_SELECTION_COUNT);
        entry.last_used_bucket = entry.last_used_bucket.max(time_bucket);
        LearningOutcome::Updated
    }

    pub fn record_candidate_selection(
        &mut self,
        stable_id: u64,
        time_bucket: u32,
        private: bool,
    ) -> LearningOutcome {
        if private {
            return LearningOutcome::SuppressedPrivate;
        }
        if !self.learning_enabled {
            return LearningOutcome::SuppressedDisabled;
        }
        if stable_id == 0 {
            return LearningOutcome::UnknownEntry;
        }
        let entry = self
            .learned_candidates
            .entry(stable_id)
            .or_insert(LearnedCandidate {
                stable_id,
                selection_count: 0,
                last_used_bucket: time_bucket,
                manual_adjustment: 0,
                selection_counts: GCounter::default(),
                manual_adjustment_ver: ManualAdjustmentVersion::default(),
            });
        entry
            .selection_counts
            .set_legacy_if_empty(entry.selection_count);
        entry.selection_count = entry
            .selection_counts
            .increment(self.node_id, MAX_SELECTION_COUNT);
        entry.last_used_bucket = entry.last_used_bucket.max(time_bucket);
        self.prune_learned();
        LearningOutcome::Updated
    }

    #[must_use]
    pub fn candidate_boost(&self, stable_id: u64, private: bool) -> f32 {
        if private || !self.learning_enabled {
            return 0.0;
        }
        self.learned_candidates
            .get(&stable_id)
            .map_or(0.0, learned_score)
    }

    #[must_use]
    pub fn candidate_boost_at(&self, stable_id: u64, current_bucket: u32, private: bool) -> f32 {
        if private || !self.learning_enabled {
            return 0.0;
        }
        self.learned_candidates
            .get(&stable_id)
            .map_or(0.0, |entry| {
                let elapsed = current_bucket.saturating_sub(entry.last_used_bucket) as f32;
                learned_selection_score(entry.selection_count)
                    * 2.0_f32.powf(-elapsed / GLOBAL_CANDIDATE_HALF_LIFE_DAYS)
                    + f32::from(entry.manual_adjustment) / 10.0
            })
    }

    /// Counts one committed choice among competing candidates, apart for compositions with
    /// text before the cursor and without (fields that expose none). The counters are keyed
    /// contextual entries, so a store written here stays readable by versions without them.
    pub fn record_candidate_choice(
        &mut self,
        stable_id: u64,
        with_context: bool,
        current_bucket: u32,
        private: bool,
    ) -> LearningOutcome {
        if private {
            return LearningOutcome::SuppressedPrivate;
        }
        if !self.learning_enabled {
            return LearningOutcome::SuppressedDisabled;
        }
        if stable_id == 0 {
            return LearningOutcome::UnknownEntry;
        }
        let key = choice_key(stable_id, with_context);
        let entry = self
            .contextual_entries
            .entry(key)
            .or_insert(ContextualEntry {
                key,
                weight: 0.0,
                last_used_bucket: current_bucket,
                updates: 0,
                update_counts: GCounter::default(),
                weight_ver: ManualAdjustmentVersion::default(),
            });
        entry.update_counts.set_legacy_if_empty(entry.updates);
        entry.updates = entry
            .update_counts
            .increment(self.node_id, MAX_SELECTION_COUNT);
        entry.last_used_bucket = entry.last_used_bucket.max(current_bucket);
        self.prune_contextual();
        LearningOutcome::Updated
    }

    /// The decayed number of committed choices of a candidate in one context class.
    #[must_use]
    pub fn candidate_choice_count(
        &self,
        stable_id: u64,
        with_context: bool,
        current_bucket: u32,
        private: bool,
    ) -> f32 {
        if private || !self.learning_enabled {
            return 0.0;
        }
        self.contextual_entries
            .get(&choice_key(stable_id, with_context))
            .map_or(0.0, |entry| {
                let elapsed = current_bucket.saturating_sub(entry.last_used_bucket) as f32;
                entry.updates as f32 * 2.0_f32.powf(-elapsed / CHOICE_HALF_LIFE_DAYS)
            })
    }

    /// Counts one committed single-slot 2-char subword correction inside a multi-word composition
    /// under an isolated namespace (`CNIME|subword-choice|v1|`) so it never pollutes direct
    /// whole-word `CNIME|choice|v1|` homepage locks while retaining `VERSION = 4` snapshot
    /// compatibility, 90-day half-life decay, CRDT `GCounter` mergeability, and `clear_learned()`.
    pub fn record_subword_choice(
        &mut self,
        stable_id: u64,
        current_bucket: u32,
        private: bool,
    ) -> LearningOutcome {
        if private {
            return LearningOutcome::SuppressedPrivate;
        }
        if !self.learning_enabled {
            return LearningOutcome::SuppressedDisabled;
        }
        if stable_id == 0 {
            return LearningOutcome::UnknownEntry;
        }
        let key = subword_choice_key(stable_id);
        let entry = self
            .contextual_entries
            .entry(key)
            .or_insert(ContextualEntry {
                key,
                weight: 0.0,
                last_used_bucket: current_bucket,
                updates: 0,
                update_counts: GCounter::default(),
                weight_ver: ManualAdjustmentVersion::default(),
            });
        entry.update_counts.set_legacy_if_empty(entry.updates);
        entry.updates = entry
            .update_counts
            .increment(self.node_id, MAX_SELECTION_COUNT);
        entry.last_used_bucket = entry.last_used_bucket.max(current_bucket);
        self.prune_contextual();
        LearningOutcome::Updated
    }

    /// The 90-day half-life decayed count of single-slot subword corrections for `stable_id`.
    #[must_use]
    pub fn subword_choice_count(
        &self,
        stable_id: u64,
        current_bucket: u32,
        private: bool,
    ) -> f32 {
        if private || !self.learning_enabled {
            return 0.0;
        }
        self.contextual_entries
            .get(&subword_choice_key(stable_id))
            .map_or(0.0, |entry| {
                let elapsed = current_bucket.saturating_sub(entry.last_used_bucket) as f32;
                entry.updates as f32 * 2.0_f32.powf(-elapsed / CHOICE_HALF_LIFE_DAYS)
            })
    }

    #[must_use]
    pub fn contextual_candidate_boost(
        &self,
        current_bucket: u32,
        context: &str,
        raw_pinyin: &str,
        candidate_text: &str,
        private: bool,
    ) -> f32 {
        self.contextual_candidate_boost_with_tokens(
            current_bucket,
            context,
            &[],
            raw_pinyin,
            candidate_text,
            private,
        )
    }

    #[must_use]
    pub fn contextual_candidate_boost_with_tokens(
        &self,
        current_bucket: u32,
        context: &str,
        semantic_tokens: &[String],
        raw_pinyin: &str,
        candidate_text: &str,
        private: bool,
    ) -> f32 {
        let Some(compact_pinyin) = compact_contextual_pinyin(raw_pinyin) else {
            return 0.0;
        };
        if private
            || !self.learning_enabled
            || !valid_contextual_input(context, &compact_pinyin, candidate_text)
        {
            return 0.0;
        }
        contextual_feature_keys_v1(context, &compact_pinyin, candidate_text)
            .into_iter()
            .chain(contextual_feature_keys_v2(
                context,
                semantic_tokens,
                &compact_pinyin,
                candidate_text,
            ))
            .into_iter()
            .filter_map(|key| self.contextual_entries.get(&key))
            .map(|entry| contextual_effective_weight(entry, current_bucket))
            .sum::<f32>()
            .clamp(-CONTEXTUAL_MAX_ABS_WEIGHT, CONTEXTUAL_MAX_ABS_WEIGHT)
    }

    pub fn record_contextual_correction(
        &mut self,
        current_bucket: u32,
        context: &str,
        raw_pinyin: &str,
        selected_text: &str,
        rejected_top_text: &str,
        private: bool,
    ) -> LearningOutcome {
        self.record_contextual_correction_with_tokens(
            current_bucket,
            context,
            &[],
            raw_pinyin,
            selected_text,
            rejected_top_text,
            private,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_contextual_correction_with_tokens(
        &mut self,
        current_bucket: u32,
        context: &str,
        semantic_tokens: &[String],
        raw_pinyin: &str,
        selected_text: &str,
        rejected_top_text: &str,
        private: bool,
    ) -> LearningOutcome {
        if private {
            return LearningOutcome::SuppressedPrivate;
        }
        if !self.learning_enabled {
            return LearningOutcome::SuppressedDisabled;
        }
        let Some(compact_pinyin) = compact_contextual_pinyin(raw_pinyin) else {
            return LearningOutcome::UnknownEntry;
        };
        if context.is_empty()
            || selected_text == rejected_top_text
            || !valid_contextual_input(context, &compact_pinyin, selected_text)
            || !valid_contextual_input(context, &compact_pinyin, rejected_top_text)
        {
            return LearningOutcome::UnknownEntry;
        }
        for key in
            contextual_feature_keys_v2(context, semantic_tokens, &compact_pinyin, selected_text)
        {
            self.update_contextual_key(key, current_bucket, CONTEXTUAL_LEARNING_RATE);
        }
        for key in
            contextual_feature_keys_v2(context, semantic_tokens, &compact_pinyin, rejected_top_text)
        {
            self.update_contextual_key(key, current_bucket, -CONTEXTUAL_LEARNING_RATE);
        }
        self.prune_contextual();
        LearningOutcome::Updated
    }

    /// Learn a small, global and decayed domain preference from an explicitly committed
    /// candidate. Only aggregate domain weights are persisted; the selected text is not stored.
    pub fn record_global_domain_selection(
        &mut self,
        current_bucket: u32,
        selected_text: &str,
        private: bool,
    ) -> LearningOutcome {
        if private {
            return LearningOutcome::SuppressedPrivate;
        }
        if !self.learning_enabled {
            return LearningOutcome::SuppressedDisabled;
        }
        let features = text_domain_features(selected_text);
        if features.is_empty() {
            return LearningOutcome::UnknownEntry;
        }
        for (domain, signal) in features {
            self.update_global_domain_key(
                global_domain_key(domain),
                current_bucket,
                GLOBAL_DOMAIN_LEARNING_RATE * signal,
            );
        }
        self.prune_contextual();
        LearningOutcome::Updated
    }

    /// Return a bounded global domain prior for an existing candidate. It cannot create recall
    /// and callers must not use it to bypass candidate-quality tiers.
    #[must_use]
    pub fn global_domain_candidate_boost(
        &self,
        current_bucket: u32,
        candidate_text: &str,
        private: bool,
    ) -> f32 {
        if private || !self.learning_enabled {
            return 0.0;
        }
        text_domain_features(candidate_text)
            .into_iter()
            .filter_map(|(domain, signal)| {
                self.contextual_entries
                    .get(&global_domain_key(domain))
                    .filter(|entry| entry.updates >= GLOBAL_DOMAIN_MIN_UPDATES)
                    .map(|entry| global_domain_effective_weight(entry, current_bucket) * signal)
            })
            .sum::<f32>()
            .clamp(0.0, GLOBAL_DOMAIN_MAX_BOOST)
    }

    /// Return an ephemeral domain-alignment prior from the current visible document context.
    /// Unlike the global profile this stores nothing and needs no repeated-history threshold.
    #[must_use]
    pub fn context_domain_candidate_boost(
        &self,
        context: &str,
        candidate_text: &str,
        private: bool,
    ) -> f32 {
        if private {
            return 0.0;
        }
        let context_features = domain_features(context, MAX_CONTEXT_CHARS);
        let candidate_features = text_domain_features(candidate_text);
        context_features
            .iter()
            .flat_map(|(context_domain, context_signal)| {
                candidate_features
                    .iter()
                    .filter(move |(candidate_domain, _)| candidate_domain == context_domain)
                    .map(move |(_, candidate_signal)| context_signal * candidate_signal)
            })
            .sum::<f32>()
            .clamp(0.0, CONTEXT_DOMAIN_MAX_BOOST)
    }

    /// Return an ephemeral lexical-continuity prior when a multi-character candidate starts with
    /// a meaningful Han character repeated in the immediate left context. This captures local
    /// constructions such as a noun followed by a choice using the same lexical head, without
    /// persisting document text or naming any product-specific term.
    #[must_use]
    pub fn context_surface_candidate_boost(
        &self,
        context: &str,
        candidate_text: &str,
        private: bool,
    ) -> f32 {
        if private || candidate_text.chars().count() < 2 {
            return 0.0;
        }
        let Some(anchor) = candidate_text.chars().next().filter(|character| {
            is_cjk(*character) && !is_low_information_context_anchor(*character)
        }) else {
            return 0.0;
        };
        context
            .chars()
            .rev()
            .filter(|character| is_cjk(*character))
            .take(CONTEXT_SURFACE_WINDOW_CHARS)
            .any(|character| character == anchor)
            .then_some(CONTEXT_SURFACE_MAX_BOOST)
            .unwrap_or(0.0)
    }

    pub fn record_new_term_evidence(
        &mut self,
        current_bucket: u32,
        context: &str,
        text: &str,
        pinyin: &str,
        is_composed_path: bool,
        private: bool,
    ) -> LearningOutcome {
        if private {
            return LearningOutcome::SuppressedPrivate;
        }
        if !self.learning_enabled {
            return LearningOutcome::SuppressedDisabled;
        }
        let characters = text.chars().count();
        let Ok(pinyin) = normalize_pinyin(pinyin) else {
            return LearningOutcome::UnknownEntry;
        };
        let syllables = pinyin.split_ascii_whitespace().count();
        if !is_composed_path
            || context.is_empty()
            || !(2..=NEW_TERM_MAX_CHARS).contains(&characters)
            || !(2..=NEW_TERM_MAX_CHARS).contains(&syllables)
            || !text.chars().all(is_cjk)
        {
            return LearningOutcome::UnknownEntry;
        }
        if let Some(existing_id) = self
            .terms
            .values()
            .find(|entry| entry.text == text && entry.pinyin == pinyin)
            .map(|entry| entry.entry_id)
        {
            return self.record_term_selection(existing_id, current_bucket, private);
        }

        let key = stable_entry_id("learned", "", text, &pinyin);
        let context_bit = 1_u64 << (fnv1a(context.as_bytes()) % 64);
        let ready = {
            let evidence = self
                .new_term_evidence
                .entry(key)
                .or_insert(NewTermEvidence {
                    key,
                    text: text.to_owned(),
                    pinyin: pinyin.clone(),
                    observations: 0,
                    context_mask: 0,
                    last_used_bucket: current_bucket,
                    observation_counts: GCounter::default(),
                });
            if evidence.text != text || evidence.pinyin != pinyin {
                return LearningOutcome::UnknownEntry;
            }
            evidence
                .observation_counts
                .set_legacy_if_empty(u32::from(evidence.observations));
            let total = evidence
                .observation_counts
                .increment(self.node_id, u32::from(u16::MAX));
            evidence.observations = u16::try_from(total).unwrap_or(u16::MAX);
            evidence.context_mask |= context_bit;
            evidence.last_used_bucket = evidence.last_used_bucket.max(current_bucket);
            evidence.observations >= NEW_TERM_MIN_OBSERVATIONS
                && evidence.context_mask.count_ones() >= NEW_TERM_MIN_DISTINCT_CONTEXTS
        };
        self.prune_new_term_evidence();
        if ready && self.terms.len() < MAX_USER_TERMS {
            let evidence = self
                .new_term_evidence
                .get(&key)
                .expect("new-term evidence survives bounded pruning")
                .clone();
            let prev_tomb_seq = self
                .tombstones
                .get(&key)
                .map_or(0, |t| t.deleted_ver.seq.max(u64::from(t.deleted_at_bucket > 0)));
            let life_ver = ManualAdjustmentVersion {
                seq: prev_tomb_seq.saturating_add(1),
                node_id: self.node_id,
            };
            let _ = self.insert_term(UserTerm {
                entry_id: key,
                text: evidence.text,
                pinyin: evidence.pinyin,
                origin: TermOrigin::Learned,
                source_id: None,
                selection_count: u32::from(evidence.observations),
                last_used_bucket: current_bucket,
                manual_adjustment: 0,
                selection_counts: evidence.observation_counts,
                manual_adjustment_ver: ManualAdjustmentVersion::default(),
                life_ver,
            });
        }
        LearningOutcome::Updated
    }

    /// Learns a word the user built by selecting its parts one after another in one composition
    /// (割 then 引 for geyin). That effort is explicit evidence, so the word is learned on first
    /// use, unlike decoder paths that need repeated observations (`record_new_term_evidence`).
    /// It is an ordinary learned term: clearing learning removes it and disabling learning hides it.
    pub fn record_composed_term(
        &mut self,
        current_bucket: u32,
        text: &str,
        pinyin: &str,
        private: bool,
    ) -> LearningOutcome {
        if private {
            return LearningOutcome::SuppressedPrivate;
        }
        if !self.learning_enabled {
            return LearningOutcome::SuppressedDisabled;
        }
        let Ok(pinyin) = normalize_pinyin(pinyin) else {
            return LearningOutcome::UnknownEntry;
        };
        let characters = text.chars().count();
        if !(2..=NEW_TERM_MAX_CHARS).contains(&characters)
            || pinyin.split_ascii_whitespace().count() != characters
            || !text.chars().all(is_cjk)
        {
            return LearningOutcome::UnknownEntry;
        }
        if let Some(existing_id) = self
            .terms
            .values()
            .find(|entry| entry.text == text && entry.pinyin == pinyin)
            .map(|entry| entry.entry_id)
        {
            return self.record_term_selection(existing_id, current_bucket, private);
        }
        let key = stable_entry_id("learned", "", text, &pinyin);
        let mut counts = GCounter::default();
        counts.increment(self.node_id, MAX_SELECTION_COUNT);
        let prev_tomb_seq = self
            .tombstones
            .remove(&key)
            .map_or(0, |t| t.deleted_ver.seq.max(u64::from(t.deleted_at_bucket > 0)));
        let life_ver = ManualAdjustmentVersion {
            seq: prev_tomb_seq.saturating_add(1),
            node_id: self.node_id,
        };
        let term = UserTerm {
            entry_id: key,
            text: text.to_owned(),
            pinyin,
            origin: TermOrigin::Learned,
            source_id: None,
            selection_count: 1,
            last_used_bucket: current_bucket,
            manual_adjustment: 0,
            selection_counts: counts,
            manual_adjustment_ver: ManualAdjustmentVersion::default(),
            life_ver,
        };
        if self.insert_term(term).is_err() {
            return LearningOutcome::UnknownEntry;
        }
        self.new_term_evidence.remove(&key);
        LearningOutcome::Updated
    }

    pub fn query(
        &self,
        pinyin: &str,
        top_k: usize,
        private: bool,
    ) -> io::Result<Vec<RankedUserTerm>> {
        let pinyin = normalize_pinyin(pinyin)?;
        if !(1..=64).contains(&top_k) {
            return Err(input_error("top-k must be between 1 and 64"));
        }
        let mut results = self
            .pinyin_index
            .get(&pinyin)
            .into_iter()
            .flatten()
            .filter_map(|id| self.terms.get(id))
            .map(|entry| {
                let learned = if private || !self.learning_enabled {
                    0.0
                } else {
                    (entry.selection_count as f32).ln_1p()
                };
                RankedUserTerm {
                    entry: entry.clone(),
                    score: 100.0 + f32::from(entry.manual_adjustment) + learned,
                }
            })
            .collect::<Vec<_>>();
        results.sort_by(|left, right| {
            right
                .score
                .total_cmp(&left.score)
                .then_with(|| {
                    origin_priority(left.entry.origin).cmp(&origin_priority(right.entry.origin))
                })
                .then_with(|| left.entry.text.cmp(&right.entry.text))
                .then_with(|| left.entry.entry_id.cmp(&right.entry.entry_id))
        });
        results.truncate(top_k);
        Ok(results)
    }

    /// Queries user terms directly by T9 continuous digits (`'2'..'9'`, optional `'1'`/`'\''`
    /// forced syllable separators) plus optional locked leading syllables in O(log N) time,
    /// avoiding `BTreeMap` reading-key truncation when competing T9 readings exceed top-8.
    pub fn query_t9_digits(
        &self,
        digits: &str,
        locked_syllables: &[String],
        top_k: usize,
        private: bool,
    ) -> io::Result<Vec<RankedUserTerm>> {
        if !(1..=64).contains(&top_k) {
            return Err(input_error("top-k must be between 1 and 64"));
        }
        let Some((clean_locked, full_digits, forced_boundaries, remaining_len)) =
            parse_t9_query_key(digits, locked_syllables)
        else {
            return Ok(Vec::new());
        };
        let Some(ids) = self.t9_digits_index.get(&full_digits) else {
            return Ok(Vec::new());
        };
        let mut results = ids
            .iter()
            .filter_map(|id| self.terms.get(id))
            .filter(|entry| {
                t9_entry_matches_locked_and_boundaries(
                    &entry.pinyin,
                    &clean_locked,
                    &forced_boundaries,
                    remaining_len,
                )
            })
            .map(|entry| self.rank_user_term(entry, private))
            .collect::<Vec<_>>();
        sort_ranked_user_terms(&mut results);
        results.truncate(top_k);
        Ok(results)
    }

    /// Queries multi-syllable (`>= 2` syllables) user terms directly by 1-digit-per-syllable
    /// T9 jianpin digits (e.g. `"2787"` or locked `["an"]` + `"787"` for `"an quan tiao shi"` -> `"安全调试"`).
    pub fn query_t9_jianpin(
        &self,
        digits: &str,
        locked_syllables: &[String],
        top_k: usize,
        private: bool,
    ) -> io::Result<Vec<RankedUserTerm>> {
        if !(1..=64).contains(&top_k) {
            return Err(input_error("top-k must be between 1 and 64"));
        }
        let mut clean_locked = Vec::with_capacity(locked_syllables.len());
        let mut jp_key = String::with_capacity(locked_syllables.len() + digits.len());
        for token in locked_syllables {
            let clean: String = token
                .bytes()
                .filter_map(|b| {
                    let lower = b.to_ascii_lowercase();
                    lower.is_ascii_lowercase().then_some(char::from(lower))
                })
                .collect();
            if clean.is_empty() {
                continue;
            }
            let Some(first_digit) = clean.as_bytes().first().copied().and_then(ascii_letter_to_t9_digit) else {
                return Ok(Vec::new());
            };
            jp_key.push(char::from(first_digit));
            clean_locked.push(clean);
        }
        let mut rem_digit_count = 0_usize;
        for b in digits.bytes() {
            match b {
                b'2'..=b'9' => {
                    jp_key.push(char::from(b));
                    rem_digit_count += 1;
                }
                b'\'' | b'1' | b' ' | b'\t' => {}
                _ => return Ok(Vec::new()),
            }
        }
        // Require at least 2 total syllables and (when leading syllables are locked) at least 1
        // trailing jianpin digit so pure locked-syllable lookups stay on full `query_t9_digits`.
        if jp_key.len() < 2 || (!clean_locked.is_empty() && rem_digit_count == 0) {
            return Ok(Vec::new());
        }
        let Some(ids) = self.t9_jianpin_index.get(&jp_key) else {
            return Ok(Vec::new());
        };
        let mut results = ids
            .iter()
            .filter_map(|id| self.terms.get(id))
            .filter(|entry| {
                clean_locked.is_empty()
                    || t9_jianpin_matches_locked(&entry.pinyin, &clean_locked)
            })
            .map(|entry| self.rank_user_term(entry, private))
            .collect::<Vec<_>>();
        sort_ranked_user_terms(&mut results);
        results.truncate(top_k);
        Ok(results)
    }

    fn rank_user_term(&self, entry: &UserTerm, private: bool) -> RankedUserTerm {
        let learned = if private || !self.learning_enabled {
            0.0
        } else {
            (entry.selection_count as f32).ln_1p()
        };
        RankedUserTerm {
            entry: entry.clone(),
            score: 100.0 + f32::from(entry.manual_adjustment) + learned,
        }
    }

    pub fn next_word_pair_count(&self) -> usize {
        self.next_word_pairs.len()
    }

    /// Records a personal contiguous Chinese bigram `(prev_word, next_word)` for next-word prediction.
    /// Rejects non-Han or out-of-range inputs (`1..=8` Han chars each) and obeys private/learning flags.
    pub fn record_next_word_pair(
        &mut self,
        prev_word: &str,
        next_word: &str,
        time_bucket: u32,
        is_private: bool,
    ) -> LearningOutcome {
        if is_private {
            return LearningOutcome::SuppressedPrivate;
        }
        if !self.learning_enabled {
            return LearningOutcome::SuppressedDisabled;
        }
        if !is_valid_next_word_token(prev_word) || !is_valid_next_word_token(next_word) {
            return LearningOutcome::UnknownEntry;
        }
        let key = stable_next_word_pair_key(prev_word, next_word);
        let inserted = !self.next_word_pairs.contains_key(&key);
        let entry = self
            .next_word_pairs
            .entry(key)
            .or_insert_with(|| NextWordPairEntry {
                key,
                prev_word: prev_word.to_owned(),
                next_word: next_word.to_owned(),
                selection_count: 0,
                counts: GCounter::default(),
                last_used_bucket: time_bucket,
            });
        entry.counts.set_legacy_if_empty(entry.selection_count);
        entry.selection_count = entry.counts.increment(self.node_id, MAX_SELECTION_COUNT);
        entry.last_used_bucket = entry.last_used_bucket.max(time_bucket);
        if inserted {
            let bucket = self
                .next_word_prev_index
                .entry(prev_word.to_owned())
                .or_default();
            if let Err(pos) = bucket.binary_search(&key) {
                bucket.insert(pos, key);
            }
        }
        self.prune_next_word_pairs();
        LearningOutcome::Updated
    }

    /// Returns personal next-word predictions following `prev_word` as `(next_word, personal_boost)`,
    /// sorted descending by boost, using 30-day day-bucket half-life decay.
    #[must_use]
    pub fn predict_next_word_pairs(
        &self,
        prev_word: &str,
        current_bucket: u32,
        limit: usize,
    ) -> Vec<(String, f32)> {
        if !self.learning_enabled || limit == 0 || prev_word.is_empty() {
            return Vec::new();
        }
        let Some(keys) = self.next_word_prev_index.get(prev_word) else {
            return Vec::new();
        };
        let mut out: Vec<(String, f32)> = keys
            .iter()
            .filter_map(|k| self.next_word_pairs.get(k))
            .filter(|e| e.prev_word == prev_word && e.selection_count > 0)
            .map(|e| {
                let boost = next_word_pair_effective_boost(e, current_bucket);
                (e.next_word.clone(), boost)
            })
            .filter(|(_, boost)| *boost > 0.01)
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out.truncate(limit);
        out
    }

    /// Returns the decayed personal boost for a specific `(prev_word, next_word)` pair (0.0 if absent).
    #[must_use]
    pub fn next_word_pair_boost(
        &self,
        prev_word: &str,
        next_word: &str,
        current_bucket: u32,
    ) -> f32 {
        if !self.learning_enabled || prev_word.is_empty() || next_word.is_empty() {
            return 0.0;
        }
        let key = stable_next_word_pair_key(prev_word, next_word);
        let Some(entry) = self.next_word_pairs.get(&key) else {
            return 0.0;
        };
        if entry.prev_word != prev_word || entry.next_word != next_word {
            return 0.0;
        }
        next_word_pair_effective_boost(entry, current_bucket)
    }

    pub fn clear_learned(&mut self) {
        self.clear_epoch = self.clear_epoch.saturating_add(1);
        self.learned_candidates.clear();
        self.contextual_entries.clear();
        self.new_term_evidence.clear();
        self.next_word_pairs.clear();
        self.next_word_prev_index.clear();
        self.terms
            .retain(|_, entry| entry.origin != TermOrigin::Learned);
        for entry in self.terms.values_mut() {
            entry.selection_count = 0;
            entry.selection_counts.clear();
            entry.last_used_bucket = 0;
        }
        self.rebuild_pinyin_index();
    }

    pub fn clear_all(&mut self) {
        self.clear_epoch = self.clear_epoch.saturating_add(1);
        self.clear_all_epoch = self.clear_all_epoch.saturating_add(1);
        self.terms.clear();
        self.tombstones.clear();
        self.source_revocations.clear();
        self.pinyin_index.clear();
        self.t9_digits_index.clear();
        self.t9_jianpin_index.clear();
        self.learned_candidates.clear();
        self.contextual_entries.clear();
        self.new_term_evidence.clear();
        self.next_word_pairs.clear();
        self.next_word_prev_index.clear();
    }

    #[must_use]
    pub const fn clear_all_epoch(&self) -> u64 {
        self.clear_all_epoch
    }

    #[must_use]
    pub fn sync_digest(&self) -> SyncDigest {
        let max_bucket = self
            .terms
            .values()
            .map(|t| t.last_used_bucket)
            .chain(self.learned_candidates.values().map(|c| c.last_used_bucket))
            .chain(self.contextual_entries.values().map(|c| c.last_used_bucket))
            .chain(self.new_term_evidence.values().map(|e| e.last_used_bucket))
            .chain(self.next_word_pairs.values().map(|p| p.last_used_bucket))
            .chain(self.tombstones.values().map(|t| t.deleted_at_bucket))
            .max()
            .unwrap_or(0);
        SyncDigest {
            clear_epoch: self.clear_epoch,
            clear_all_epoch: self.clear_all_epoch,
            max_bucket,
            term_count: self.terms.len(),
            learned_count: self.learned_candidates.len(),
        }
    }

    /// Exports CRDT state slices changed since `since_bucket` (`0` = full export), bounded per
    /// serialized chunk (`<= 2 MiB`, strictly below QUIC's 4 MiB stream frame cap).
    pub fn export_sync_chunks(
        &self,
        since_bucket: u32,
        max_chunk_bytes: usize,
    ) -> io::Result<Vec<Vec<u8>>> {
        let max_bytes = max_chunk_bytes.clamp(16 * 1024, MAX_SYNC_CHUNK_BYTES);
        // Tombstones and source revocations are compact and may come from bucketless deletes
        // (`remove_term`, `revoke_source`), so always include them on incremental sync.
        let tombstones: Vec<TombstoneEntry> = self.tombstones.values().copied().collect();
        let source_revocations: Vec<SourceRevocationEntry> = self
            .source_revocations
            .iter()
            .map(|(source_id, &ver)| SourceRevocationEntry {
                source_id: source_id.clone(),
                ver,
            })
            .collect();
        let terms: Vec<UserTerm> = self
            .terms
            .values()
            .filter(|t| {
                since_bucket == 0
                    || t.last_used_bucket >= since_bucket
                    || t.last_used_bucket == 0
                    || t.manual_adjustment_ver.seq > 0
                    || t.life_ver.seq > 0
            })
            .cloned()
            .collect();
        let learned: Vec<LearnedCandidate> = self
            .learned_candidates
            .values()
            .filter(|c| {
                since_bucket == 0
                    || c.last_used_bucket >= since_bucket
                    || c.last_used_bucket == 0
                    || c.manual_adjustment_ver.seq > 0
            })
            .cloned()
            .collect();
        let contextual: Vec<ContextualEntry> = self
            .contextual_entries
            .values()
            .filter(|c| since_bucket == 0 || c.last_used_bucket >= since_bucket)
            .cloned()
            .collect();
        let evidence: Vec<NewTermEvidence> = self
            .new_term_evidence
            .values()
            .filter(|e| since_bucket == 0 || e.last_used_bucket >= since_bucket)
            .cloned()
            .collect();
        let next_word_pairs: Vec<NextWordPairEntry> = self
            .next_word_pairs
            .values()
            .filter(|p| since_bucket == 0 || p.last_used_bucket >= since_bucket)
            .cloned()
            .collect();

        #[derive(Clone)]
        enum SyncItem {
            Tomb(TombstoneEntry),
            Revocation(SourceRevocationEntry),
            Term(UserTerm),
            Learned(LearnedCandidate),
            Contextual(ContextualEntry),
            Evidence(NewTermEvidence),
            NextWordPair(NextWordPairEntry),
        }

        let mut items = Vec::with_capacity(
            tombstones.len()
                + source_revocations.len()
                + terms.len()
                + learned.len()
                + contextual.len()
                + evidence.len()
                + next_word_pairs.len(),
        );
        items.extend(tombstones.into_iter().map(SyncItem::Tomb));
        items.extend(source_revocations.into_iter().map(SyncItem::Revocation));
        items.extend(terms.into_iter().map(SyncItem::Term));
        items.extend(learned.into_iter().map(SyncItem::Learned));
        items.extend(contextual.into_iter().map(SyncItem::Contextual));
        items.extend(evidence.into_iter().map(SyncItem::Evidence));
        items.extend(next_word_pairs.into_iter().map(SyncItem::NextWordPair));

        let build_chunk = |slice: &[SyncItem], idx: u32, total: u32| -> SyncChunk {
            let mut chunk = SyncChunk {
                clear_epoch: self.clear_epoch,
                clear_all_epoch: self.clear_all_epoch,
                chunk_index: idx,
                total_chunks: total,
                tombstones: Vec::new(),
                source_revocations: Vec::new(),
                terms: Vec::new(),
                learned_candidates: Vec::new(),
                contextual_entries: Vec::new(),
                new_term_evidence: Vec::new(),
                next_word_pairs: Vec::new(),
            };
            for item in slice {
                match item {
                    SyncItem::Tomb(v) => chunk.tombstones.push(*v),
                    SyncItem::Revocation(v) => chunk.source_revocations.push(v.clone()),
                    SyncItem::Term(v) => chunk.terms.push(v.clone()),
                    SyncItem::Learned(v) => chunk.learned_candidates.push(v.clone()),
                    SyncItem::Contextual(v) => chunk.contextual_entries.push(v.clone()),
                    SyncItem::Evidence(v) => chunk.new_term_evidence.push(v.clone()),
                    SyncItem::NextWordPair(v) => chunk.next_word_pairs.push(v.clone()),
                }
            }
            chunk
        };

        let mut groups: Vec<SyncChunk> = Vec::new();
        if items.is_empty() {
            groups.push(build_chunk(&[], 0, 1));
        } else {
            let mut cursor = 0_usize;
            while cursor < items.len() {
                let mut take = (items.len() - cursor).min(4096);
                loop {
                    // Probe with worst-case decimal width for chunk_index/total_chunks so patching
                    // final indices can never push the serialized chunk over `max_bytes`.
                    let probe = build_chunk(&items[cursor..cursor + take], u32::MAX, u32::MAX);
                    let encoded_len = serde_json::to_vec(&probe).map_err(invalid)?.len() + 12;
                    if encoded_len <= max_bytes || take == 1 {
                        groups.push(probe);
                        cursor += take;
                        break;
                    }
                    take = (take / 2).max(1);
                }
            }
        }
        let total = u32::try_from(groups.len()).map_err(invalid)?;
        let mut out = Vec::with_capacity(groups.len());
        for (idx, mut chunk) in groups.into_iter().enumerate() {
            chunk.chunk_index = u32::try_from(idx).map_err(invalid)?;
            chunk.total_chunks = total;
            let payload = serde_json::to_vec(&chunk).map_err(invalid)?;
            let mut framed = Vec::with_capacity(12 + payload.len());
            framed.extend_from_slice(SYNC_CHUNK_MAGIC);
            framed.extend_from_slice(&crc32(&payload).to_le_bytes());
            framed.extend_from_slice(&payload);
            out.push(framed);
        }
        Ok(out)
    }

    pub fn apply_sync_chunks(&mut self, chunks: &[Vec<u8>]) -> io::Result<bool> {
        if chunks.is_empty() {
            return Ok(false);
        }
        const MAX_SYNC_CHUNKS: usize = 2_048;
        if chunks.len() > MAX_SYNC_CHUNKS {
            return Err(invalid("too many CRDT sync chunks"));
        }
        let mut remote = Self::default();
        let mut seen_epochs: Option<(u64, u64)> = None;
        let mut expected_total: Option<u32> = None;
        let mut seen_indices = BTreeSet::new();
        let mut decoded_tombstones = 0_usize;
        let mut decoded_revocations = 0_usize;
        let mut decoded_terms = 0_usize;
        let mut decoded_learned = 0_usize;
        let mut decoded_contextual = 0_usize;
        let mut decoded_evidence = 0_usize;
        let mut decoded_next_word_pairs = 0_usize;
        let mut total_bytes = 0_usize;
        for raw in chunks {
            total_bytes = total_bytes.saturating_add(raw.len());
            if total_bytes > 2 * MAX_SNAPSHOT_BYTES {
                return Err(invalid("CRDT sync chunks exceed aggregate size limit"));
            }
            if raw.len() < 12 || raw.len() > MAX_SNAPSHOT_BYTES || &raw[..8] != SYNC_CHUNK_MAGIC {
                return Err(invalid("invalid CRDT sync chunk header"));
            }
            let payload = &raw[12..];
            if crc32(payload) != u32::from_le_bytes(raw[8..12].try_into().unwrap()) {
                return Err(invalid("CRDT sync chunk checksum mismatch"));
            }
            let chunk: SyncChunk = serde_json::from_slice(payload).map_err(invalid)?;
            if chunk.total_chunks == 0 || chunk.chunk_index >= chunk.total_chunks {
                return Err(invalid("invalid CRDT sync chunk index metadata"));
            }
            if let Some(total) = expected_total {
                if total != chunk.total_chunks {
                    return Err(invalid("inconsistent total_chunks across sync chunks"));
                }
            } else {
                expected_total = Some(chunk.total_chunks);
            }
            if !seen_indices.insert(chunk.chunk_index) {
                return Err(invalid("duplicate chunk_index in CRDT sync chunks"));
            }
            if let Some((prev_epoch, prev_all_epoch)) = seen_epochs {
                if prev_epoch != chunk.clear_epoch || prev_all_epoch != chunk.clear_all_epoch {
                    return Err(invalid("inconsistent clear epochs across sync chunks"));
                }
            } else {
                seen_epochs = Some((chunk.clear_epoch, chunk.clear_all_epoch));
                remote.clear_epoch = chunk.clear_epoch;
                remote.clear_all_epoch = chunk.clear_all_epoch;
            }
            decoded_tombstones = decoded_tombstones.saturating_add(chunk.tombstones.len());
            decoded_revocations = decoded_revocations.saturating_add(chunk.source_revocations.len());
            decoded_terms = decoded_terms.saturating_add(chunk.terms.len());
            decoded_learned = decoded_learned.saturating_add(chunk.learned_candidates.len());
            decoded_contextual = decoded_contextual.saturating_add(chunk.contextual_entries.len());
            decoded_evidence = decoded_evidence.saturating_add(chunk.new_term_evidence.len());
            decoded_next_word_pairs =
                decoded_next_word_pairs.saturating_add(chunk.next_word_pairs.len());
            if decoded_tombstones > MAX_TOMBSTONES.saturating_mul(2)
                || decoded_revocations > MAX_SOURCE_REVOCATIONS.saturating_mul(2)
                || decoded_terms > MAX_USER_TERMS.saturating_mul(2)
                || decoded_learned > MAX_LEARNED_CANDIDATES.saturating_mul(2)
                || decoded_contextual > MAX_CONTEXTUAL_ENTRIES.saturating_mul(2)
                || decoded_evidence > MAX_NEW_TERM_EVIDENCE.saturating_mul(2)
                || decoded_next_word_pairs > MAX_NEXT_WORD_PAIRS.saturating_mul(2)
            {
                return Err(invalid("CRDT sync chunks exceed aggregate item limits"));
            }
            for t in chunk.tombstones {
                merge_tombstone_entry(&mut remote.tombstones, t);
            }
            for rev in chunk.source_revocations {
                validate_source_id(&rev.source_id)?;
                merge_source_revocation(&mut remote.source_revocations, rev.source_id, rev.ver);
            }
            for mut entry in chunk.terms {
                validate_stored_term(&entry)?;
                entry.selection_counts.set_legacy_if_empty(entry.selection_count);
                entry.selection_count = entry.selection_counts.total(MAX_SELECTION_COUNT);
                if let Some(existing) = remote.terms.remove(&entry.entry_id) {
                    remote
                        .terms
                        .insert(entry.entry_id, combine_user_terms(existing, entry));
                } else {
                    remote.terms.insert(entry.entry_id, entry);
                }
            }
            for mut cand in chunk.learned_candidates {
                if cand.stable_id == 0
                    || cand.selection_count > MAX_SELECTION_COUNT
                    || cand.manual_adjustment.unsigned_abs() > MAX_MANUAL_ADJUSTMENT as u16
                {
                    return Err(invalid("invalid learned candidate in sync chunk"));
                }
                cand.selection_counts.set_legacy_if_empty(cand.selection_count);
                cand.selection_count = cand.selection_counts.total(MAX_SELECTION_COUNT);
                merge_learned_candidate(&mut remote.learned_candidates, cand);
            }
            for mut ctx_entry in chunk.contextual_entries {
                if ctx_entry.key == 0
                    || !ctx_entry.weight.is_finite()
                    || ctx_entry.weight.abs() > CONTEXTUAL_MAX_ABS_WEIGHT
                {
                    return Err(invalid("invalid contextual entry in sync chunk"));
                }
                ctx_entry.update_counts.set_legacy_if_empty(ctx_entry.updates);
                ctx_entry.updates = ctx_entry.update_counts.total(MAX_SELECTION_COUNT);
                merge_contextual_entry(&mut remote.contextual_entries, ctx_entry);
            }
            for mut ev in chunk.new_term_evidence {
                validate_new_term_evidence(&ev)?;
                ev.observation_counts
                    .set_legacy_if_empty(u32::from(ev.observations));
                ev.observations =
                    u16::try_from(ev.observation_counts.total(u32::from(u16::MAX)))
                        .unwrap_or(u16::MAX);
                merge_new_term_evidence_entry(&mut remote.new_term_evidence, ev);
            }
            for mut pair in chunk.next_word_pairs {
                validate_next_word_pair_entry(&pair)?;
                pair.counts.set_legacy_if_empty(pair.selection_count);
                pair.selection_count = pair.counts.total(MAX_SELECTION_COUNT);
                merge_next_word_pair_entry(&mut remote.next_word_pairs, pair);
            }
        }
        let total = expected_total.ok_or_else(|| invalid("missing sync chunk metadata"))?;
        if seen_indices.len() != total as usize {
            return Err(invalid("incomplete CRDT sync chunk set"));
        }
        remote.prune_tombstones();
        remote.prune_source_revocations();
        remote.prune_learned();
        remote.prune_contextual();
        remote.prune_new_term_evidence();
        remote.prune_next_word_pairs();
        remote.prune_terms();
        remote.rebuild_pinyin_index();
        remote.rebuild_next_word_index();
        Ok(self.merge_crdt(&remote))
    }

    /// Commutative, associative, idempotent CRDT state merge preserving `(clear_all_epoch, clear_epoch)`,
    /// per-device `GCounter` sums, causal tombstones & source revocations, `Explicit > Learned > Imported`
    /// resolution, and clock-independent deterministic capacity eviction.
    pub fn merge_crdt(&mut self, remote: &Self) -> bool {
        let mut changed = false;

        if remote.clear_all_epoch < self.clear_all_epoch {
            return false;
        }
        if remote.clear_all_epoch > self.clear_all_epoch {
            self.terms.clear();
            self.tombstones.clear();
            self.source_revocations.clear();
            self.pinyin_index.clear();
            self.t9_digits_index.clear();
            self.t9_jianpin_index.clear();
            self.learned_candidates.clear();
            self.contextual_entries.clear();
            self.new_term_evidence.clear();
            self.next_word_pairs.clear();
            self.next_word_prev_index.clear();
            self.clear_all_epoch = remote.clear_all_epoch;
            self.clear_epoch = remote.clear_epoch;
            changed = true;
        }

        if remote.clear_epoch > self.clear_epoch {
            self.learned_candidates.clear();
            self.contextual_entries.clear();
            self.new_term_evidence.clear();
            self.next_word_pairs.clear();
            self.next_word_prev_index.clear();
            self.terms
                .retain(|_, entry| entry.origin != TermOrigin::Learned);
            for entry in self.terms.values_mut() {
                entry.selection_count = 0;
                entry.selection_counts.clear();
                entry.last_used_bucket = 0;
            }
            self.clear_epoch = remote.clear_epoch;
            changed = true;
        }
        let accept_remote_learning = remote.clear_epoch == self.clear_epoch;

        for &tomb in remote.tombstones.values() {
            if merge_tombstone_entry(&mut self.tombstones, tomb) {
                changed = true;
            }
        }
        self.prune_tombstones();

        for (src, &ver) in &remote.source_revocations {
            if merge_source_revocation(&mut self.source_revocations, src.clone(), ver) {
                changed = true;
            }
        }
        self.prune_source_revocations();

        let prev_terms_len = self.terms.len();
        self.terms.retain(|entry_id, term| {
            !term_is_suppressed(term, self.tombstones.get(entry_id), &self.source_revocations)
        });
        if self.terms.len() != prev_terms_len {
            changed = true;
        }
        if changed {
            self.rebuild_pinyin_index();
        }

        let merge_term_into_self = |this: &mut Self, incoming: UserTerm| -> bool {
            if term_is_suppressed(
                &incoming,
                this.tombstones.get(&incoming.entry_id),
                &this.source_revocations,
            ) {
                return false;
            }
            let existing_id = if this.terms.contains_key(&incoming.entry_id) {
                Some(incoming.entry_id)
            } else {
                this.pinyin_index
                    .get(&incoming.pinyin)
                    .into_iter()
                    .flatten()
                    .copied()
                    .find(|id| {
                        this.terms.get(id).is_some_and(|existing| {
                            existing.text == incoming.text && existing.source_id == incoming.source_id
                        })
                    })
            };
            if let Some(eid) = existing_id {
                let existing = this.terms.remove(&eid).expect("existing_id present");
                let combined = combine_user_terms(existing.clone(), incoming);
                let mut mutated = combined != existing;
                if combined.entry_id != eid {
                    this.unindex_term_entry(eid, &existing.pinyin);
                    this.index_term_entry(combined.entry_id, &combined.pinyin);
                    mutated = true;
                }
                this.terms.insert(combined.entry_id, combined);
                mutated
            } else {
                let id = incoming.entry_id;
                this.index_term_entry(id, &incoming.pinyin);
                this.terms.insert(id, incoming);
                true
            }
        };

        for rterm_orig in remote.terms.values() {
            if rterm_orig.origin == TermOrigin::Learned && !accept_remote_learning {
                continue;
            }
            let mut rterm = rterm_orig.clone();
            if !accept_remote_learning {
                rterm.selection_count = 0;
                rterm.selection_counts.clear();
                rterm.last_used_bucket = 0;
            } else {
                rterm.selection_counts.set_legacy_if_empty(rterm.selection_count);
                rterm.selection_count = rterm.selection_counts.total(MAX_SELECTION_COUNT);
            }
            if merge_term_into_self(self, rterm) {
                changed = true;
            }
        }

        if accept_remote_learning {
            for rcand in remote.learned_candidates.values() {
                let mut rc = rcand.clone();
                rc.selection_counts.set_legacy_if_empty(rc.selection_count);
                rc.selection_count = rc.selection_counts.total(MAX_SELECTION_COUNT);
                if merge_learned_candidate(&mut self.learned_candidates, rc) {
                    changed = true;
                }
            }
            if self.prune_learned() {
                changed = true;
            }

            for rctx in remote.contextual_entries.values() {
                let mut rc = rctx.clone();
                rc.update_counts.set_legacy_if_empty(rc.updates);
                rc.updates = rc.update_counts.total(MAX_SELECTION_COUNT);
                if merge_contextual_entry(&mut self.contextual_entries, rc) {
                    changed = true;
                }
            }
            if self.prune_contextual() {
                changed = true;
            }

            for rev in remote.new_term_evidence.values() {
                let mut rv = rev.clone();
                rv.observation_counts
                    .set_legacy_if_empty(u32::from(rv.observations));
                rv.observations = u16::try_from(rv.observation_counts.total(u32::from(u16::MAX)))
                    .unwrap_or(u16::MAX);
                if merge_new_term_evidence_entry(&mut self.new_term_evidence, rv) {
                    changed = true;
                }
            }
            if self.prune_new_term_evidence() {
                changed = true;
            }

            for rpair in remote.next_word_pairs.values() {
                let mut rp = rpair.clone();
                rp.counts.set_legacy_if_empty(rp.selection_count);
                rp.selection_count = rp.counts.total(MAX_SELECTION_COUNT);
                if merge_next_word_pair_entry(&mut self.next_word_pairs, rp) {
                    changed = true;
                }
            }
            if self.prune_next_word_pairs() {
                changed = true;
            }

            // Deterministically promote qualifying NewTermEvidence entries and merge them
            // associatively into any existing term (by entry_id or surface key).
            let ready_entries: Vec<NewTermEvidence> = self
                .new_term_evidence
                .values()
                .filter(|ev| {
                    ev.observations >= NEW_TERM_MIN_OBSERVATIONS
                        && ev.context_mask.count_ones() >= NEW_TERM_MIN_DISTINCT_CONTEXTS
                })
                .cloned()
                .collect();
            for ev in ready_entries {
                let promoted = UserTerm {
                    entry_id: ev.key,
                    text: ev.text,
                    pinyin: ev.pinyin,
                    origin: TermOrigin::Learned,
                    source_id: None,
                    selection_count: u32::from(ev.observations),
                    last_used_bucket: ev.last_used_bucket,
                    manual_adjustment: 0,
                    selection_counts: ev.observation_counts,
                    manual_adjustment_ver: ManualAdjustmentVersion::default(),
                    life_ver: ManualAdjustmentVersion {
                        seq: 1,
                        node_id: [0_u8; 8],
                    },
                };
                if merge_term_into_self(self, promoted) {
                    changed = true;
                }
            }
        }

        if self.prune_terms() {
            changed = true;
        }
        if changed {
            self.rebuild_pinyin_index();
            self.rebuild_next_word_index();
        }
        changed
    }

    pub fn encode_snapshot(&self) -> io::Result<Vec<u8>> {
        let snapshot = Snapshot {
            schema_version: VERSION,
            learning_enabled: self.learning_enabled,
            node_id: self.node_id,
            clear_epoch: self.clear_epoch,
            clear_all_epoch: self.clear_all_epoch,
            tombstones: self.tombstones.values().copied().collect(),
            source_revocations: self
                .source_revocations
                .iter()
                .map(|(source_id, &ver)| SourceRevocationEntry {
                    source_id: source_id.clone(),
                    ver,
                })
                .collect(),
            terms: self.terms.values().cloned().collect(),
            learned_candidates: self.learned_candidates.values().cloned().collect(),
            contextual_entries: self.contextual_entries.values().cloned().collect(),
            new_term_evidence: self.new_term_evidence.values().cloned().collect(),
            next_word_pairs: self.next_word_pairs.values().cloned().collect(),
        };
        let payload = serde_json::to_vec(&snapshot).map_err(invalid)?;
        if payload.len() > MAX_SNAPSHOT_BYTES {
            return Err(invalid("user data snapshot exceeds size limit"));
        }
        let mut output = Vec::with_capacity(16 + payload.len());
        output.extend_from_slice(MAGIC);
        output.extend_from_slice(&VERSION.to_le_bytes());
        output.extend_from_slice(&crc32(&payload).to_le_bytes());
        output.extend_from_slice(&payload);
        Ok(output)
    }

    pub fn decode_snapshot(data: &[u8]) -> io::Result<Self> {
        if data.len() < 16 || data.len() > 16 + MAX_SNAPSHOT_BYTES || &data[..8] != MAGIC {
            return Err(invalid("invalid user data snapshot header"));
        }
        let version = u32::from_le_bytes(data[8..12].try_into().unwrap());
        if !(MIN_READABLE_VERSION..=VERSION).contains(&version) {
            return Err(invalid("unsupported user data snapshot version"));
        }
        let payload = &data[16..];
        if crc32(payload) != u32::from_le_bytes(data[12..16].try_into().unwrap()) {
            return Err(invalid("user data snapshot checksum mismatch"));
        }
        let snapshot: Snapshot = serde_json::from_slice(payload).map_err(invalid)?;
        if snapshot.schema_version != version
            || snapshot.terms.len() > MAX_USER_TERMS
            || snapshot.learned_candidates.len() > MAX_LEARNED_CANDIDATES
            || snapshot.contextual_entries.len() > MAX_CONTEXTUAL_ENTRIES
            || snapshot.new_term_evidence.len() > MAX_NEW_TERM_EVIDENCE
            || snapshot.next_word_pairs.len() > MAX_NEXT_WORD_PAIRS
            || snapshot.tombstones.len() > MAX_TOMBSTONES
            || snapshot.source_revocations.len() > MAX_SOURCE_REVOCATIONS
        {
            return Err(invalid("user data snapshot exceeds schema limits"));
        }
        let mut value = Self {
            learning_enabled: snapshot.learning_enabled,
            node_id: snapshot.node_id,
            clear_epoch: snapshot.clear_epoch,
            clear_all_epoch: snapshot.clear_all_epoch,
            tombstones: BTreeMap::new(),
            source_revocations: BTreeMap::new(),
            terms: BTreeMap::new(),
            pinyin_index: BTreeMap::new(),
            t9_digits_index: BTreeMap::new(),
            t9_jianpin_index: BTreeMap::new(),
            learned_candidates: BTreeMap::new(),
            contextual_entries: BTreeMap::new(),
            new_term_evidence: BTreeMap::new(),
            next_word_pairs: BTreeMap::new(),
            next_word_prev_index: BTreeMap::new(),
        };
        for tomb in snapshot.tombstones {
            merge_tombstone_entry(&mut value.tombstones, tomb);
        }
        for rev in snapshot.source_revocations {
            validate_source_id(&rev.source_id)?;
            merge_source_revocation(&mut value.source_revocations, rev.source_id, rev.ver);
        }
        for mut entry in snapshot.terms {
            validate_stored_term(&entry)?;
            entry
                .selection_counts
                .set_legacy_if_empty(entry.selection_count);
            entry.selection_count = entry.selection_counts.total(MAX_SELECTION_COUNT);
            if version < 4 && entry.manual_adjustment != 0 && entry.manual_adjustment_ver.seq == 0 {
                entry.manual_adjustment_ver.seq = 1;
            }
            value.insert_term(entry)?;
        }
        for mut entry in snapshot.learned_candidates {
            if entry.stable_id == 0
                || entry.selection_count > MAX_SELECTION_COUNT
                || entry.manual_adjustment.unsigned_abs() > MAX_MANUAL_ADJUSTMENT as u16
            {
                return Err(invalid("invalid learned candidate entry"));
            }
            entry
                .selection_counts
                .set_legacy_if_empty(entry.selection_count);
            entry.selection_count = entry.selection_counts.total(MAX_SELECTION_COUNT);
            if version < 4 && entry.manual_adjustment != 0 && entry.manual_adjustment_ver.seq == 0 {
                entry.manual_adjustment_ver.seq = 1;
            }
            if value
                .learned_candidates
                .insert(entry.stable_id, entry)
                .is_some()
            {
                return Err(invalid("invalid learned candidate entry"));
            }
        }
        for mut entry in snapshot.contextual_entries {
            if entry.key == 0
                || !entry.weight.is_finite()
                || entry.weight.abs() > CONTEXTUAL_MAX_ABS_WEIGHT
            {
                return Err(invalid("invalid contextual personalization entry"));
            }
            entry.update_counts.set_legacy_if_empty(entry.updates);
            entry.updates = entry.update_counts.total(MAX_SELECTION_COUNT);
            if value.contextual_entries.insert(entry.key, entry).is_some() {
                return Err(invalid("invalid contextual personalization entry"));
            }
        }
        for mut entry in snapshot.new_term_evidence {
            validate_new_term_evidence(&entry)?;
            entry
                .observation_counts
                .set_legacy_if_empty(u32::from(entry.observations));
            entry.observations =
                u16::try_from(entry.observation_counts.total(u32::from(u16::MAX)))
                    .unwrap_or(u16::MAX);
            if value.new_term_evidence.insert(entry.key, entry).is_some() {
                return Err(invalid("duplicate new-term evidence entry"));
            }
        }
        for mut pair in snapshot.next_word_pairs {
            validate_next_word_pair_entry(&pair)?;
            pair.counts.set_legacy_if_empty(pair.selection_count);
            pair.selection_count = pair.counts.total(MAX_SELECTION_COUNT);
            if value.next_word_pairs.insert(pair.key, pair).is_some() {
                return Err(invalid("duplicate next-word pair entry"));
            }
        }
        value.rebuild_next_word_index();
        Ok(value)
    }

    pub fn write_snapshot(&self, path: &Path) -> io::Result<()> {
        static SNAPSHOT_TEMP_SEQ: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        use std::io::Write;
        let bytes = self.encode_snapshot()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let seq = SNAPSHOT_TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = path.with_extension(format!("tmp-{}-{seq}", std::process::id()));
        let write_res = (|| -> io::Result<()> {
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
        if let Err(err) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
        Ok(())
    }

    pub fn read_snapshot(path: &Path) -> io::Result<Self> {
        Self::decode_snapshot(&fs::read(path)?)
    }

    fn insert_term(&mut self, entry: UserTerm) -> io::Result<()> {
        if self.terms.len() >= MAX_USER_TERMS && !self.terms.contains_key(&entry.entry_id) {
            return Err(input_error("user term store exceeds limit"));
        }
        if self
            .pinyin_index
            .get(&entry.pinyin)
            .into_iter()
            .flatten()
            .filter_map(|id| self.terms.get(id))
            .any(|current| {
                current.entry_id != entry.entry_id
                    && current.text == entry.text
                    && current.pinyin == entry.pinyin
                    && current.source_id == entry.source_id
            })
        {
            return Err(input_error("duplicate user term"));
        }
        if let Some(previous) = self.terms.get(&entry.entry_id) {
            if previous.text != entry.text
                || previous.pinyin != entry.pinyin
                || previous.source_id != entry.source_id
                || previous.origin != entry.origin
            {
                return Err(invalid("stable user term ID collision"));
            }
            return Ok(());
        }
        self.index_term_entry(entry.entry_id, &entry.pinyin);
        self.terms.insert(entry.entry_id, entry);
        Ok(())
    }

    fn index_term_entry(&mut self, entry_id: u64, pinyin: &str) {
        insert_sorted_id(&mut self.pinyin_index, pinyin, entry_id);
        let (full_t9, jp_t9) = pinyin_t9_keys(pinyin);
        if let Some(digits) = full_t9 {
            insert_sorted_id(&mut self.t9_digits_index, &digits, entry_id);
        }
        if let Some(jp) = jp_t9 {
            insert_sorted_id(&mut self.t9_jianpin_index, &jp, entry_id);
        }
    }

    fn unindex_term_entry(&mut self, entry_id: u64, pinyin: &str) {
        remove_sorted_id(&mut self.pinyin_index, pinyin, entry_id);
        let (full_t9, jp_t9) = pinyin_t9_keys(pinyin);
        if let Some(digits) = full_t9 {
            remove_sorted_id(&mut self.t9_digits_index, &digits, entry_id);
        }
        if let Some(jp) = jp_t9 {
            remove_sorted_id(&mut self.t9_jianpin_index, &jp, entry_id);
        }
    }

    fn rebuild_pinyin_index(&mut self) {
        self.pinyin_index.clear();
        self.t9_digits_index.clear();
        self.t9_jianpin_index.clear();
        for (&id, term) in &self.terms {
            self.pinyin_index
                .entry(term.pinyin.clone())
                .or_default()
                .push(id);
            let (full_t9, jp_t9) = pinyin_t9_keys(&term.pinyin);
            if let Some(digits) = full_t9 {
                self.t9_digits_index.entry(digits).or_default().push(id);
            }
            if let Some(jp) = jp_t9 {
                self.t9_jianpin_index.entry(jp).or_default().push(id);
            }
        }
    }

    fn rebuild_next_word_index(&mut self) {
        self.next_word_prev_index.clear();
        for (&key, entry) in &self.next_word_pairs {
            self.next_word_prev_index
                .entry(entry.prev_word.clone())
                .or_default()
                .push(key);
        }
    }

    fn prune_next_word_pairs(&mut self) -> bool {
        if self.next_word_pairs.len() <= MAX_NEXT_WORD_PAIRS {
            return false;
        }
        let remove_count = self.next_word_pairs.len() - MAX_NEXT_WORD_PAIRS;
        let mut keys: Vec<(u32, u32, u64)> = self
            .next_word_pairs
            .values()
            .map(|e| (e.last_used_bucket, e.selection_count, e.key))
            .collect();
        keys.select_nth_unstable(remove_count);
        for &(_, _, key) in &keys[..remove_count] {
            self.next_word_pairs.remove(&key);
        }
        self.rebuild_next_word_index();
        true
    }

    fn prune_tombstones(&mut self) {
        if self.tombstones.len() <= MAX_TOMBSTONES {
            return;
        }
        let remove_count = self.tombstones.len() - MAX_TOMBSTONES;
        let mut keys: Vec<((u64, [u8; 8]), u32, u64)> = self
            .tombstones
            .iter()
            .map(|(&entry_id, t)| (t.deleted_ver.cmp_key(), t.deleted_at_bucket, entry_id))
            .collect();
        keys.select_nth_unstable(remove_count);
        for (_, _, id) in &keys[..remove_count] {
            self.tombstones.remove(id);
        }
    }

    fn prune_source_revocations(&mut self) {
        if self.source_revocations.len() <= MAX_SOURCE_REVOCATIONS {
            return;
        }
        let remove_count = self.source_revocations.len() - MAX_SOURCE_REVOCATIONS;
        let mut keys: Vec<((u64, [u8; 8]), String)> = self
            .source_revocations
            .iter()
            .map(|(src, ver)| (ver.cmp_key(), src.clone()))
            .collect();
        keys.select_nth_unstable(remove_count);
        for (_, src) in &keys[..remove_count] {
            self.source_revocations.remove(src);
        }
    }

    fn prune_terms(&mut self) -> bool {
        let before = self.terms.len();
        self.prune_terms_to(MAX_USER_TERMS);
        self.terms.len() != before
    }

    /// Deterministic clock-independent O(N) eviction preferring to retain `Explicit > Imported > Learned`
    /// and manually adjusted entries before recency/frequency, so every replica converges bit-for-bit
    /// regardless of merge order or wall clock.
    pub fn prune_terms_to(&mut self, max_terms: usize) {
        if self.terms.len() <= max_terms {
            return;
        }
        let remove_count = self.terms.len() - max_terms;
        let mut keys: Vec<(u8, bool, u32, u32, u64)> = self
            .terms
            .values()
            .map(|entry| {
                (
                    origin_eviction_rank(entry.origin),
                    entry.manual_adjustment != 0,
                    entry.last_used_bucket,
                    entry.selection_count,
                    entry.entry_id,
                )
            })
            .collect();
        keys.select_nth_unstable(remove_count);
        for &(_, _, _, _, id) in &keys[..remove_count] {
            self.terms.remove(&id);
        }
        self.rebuild_pinyin_index();
    }

    fn prune_learned(&mut self) -> bool {
        if self.learned_candidates.len() <= MAX_LEARNED_CANDIDATES {
            return false;
        }
        let remove_count = self.learned_candidates.len() - MAX_LEARNED_CANDIDATES;
        let mut keys: Vec<(bool, u32, u32, u64)> = self
            .learned_candidates
            .values()
            .map(|entry| {
                (
                    entry.manual_adjustment != 0,
                    entry.last_used_bucket,
                    entry.selection_count,
                    entry.stable_id,
                )
            })
            .collect();
        keys.select_nth_unstable(remove_count);
        for &(_, _, _, id) in &keys[..remove_count] {
            self.learned_candidates.remove(&id);
        }
        true
    }

    fn update_contextual_key(&mut self, key: u64, current_bucket: u32, delta: f32) {
        let entry = self
            .contextual_entries
            .entry(key)
            .or_insert(ContextualEntry {
                key,
                weight: 0.0,
                last_used_bucket: current_bucket,
                updates: 0,
                update_counts: GCounter::default(),
                weight_ver: ManualAdjustmentVersion::default(),
            });
        entry.weight = contextual_effective_weight(entry, current_bucket);
        entry.weight =
            (entry.weight + delta).clamp(-CONTEXTUAL_MAX_ABS_WEIGHT, CONTEXTUAL_MAX_ABS_WEIGHT);
        entry.last_used_bucket = entry.last_used_bucket.max(current_bucket);
        entry.update_counts.set_legacy_if_empty(entry.updates);
        entry.updates = entry
            .update_counts
            .increment(self.node_id, MAX_SELECTION_COUNT);
        entry.weight_ver = ManualAdjustmentVersion {
            seq: entry.weight_ver.seq.saturating_add(1),
            node_id: self.node_id,
        };
    }

    fn update_global_domain_key(&mut self, key: u64, current_bucket: u32, delta: f32) {
        let entry = self
            .contextual_entries
            .entry(key)
            .or_insert(ContextualEntry {
                key,
                weight: 0.0,
                last_used_bucket: current_bucket,
                updates: 0,
                update_counts: GCounter::default(),
                weight_ver: ManualAdjustmentVersion::default(),
            });
        entry.weight = global_domain_effective_weight(entry, current_bucket);
        entry.weight = (entry.weight + delta).clamp(0.0, GLOBAL_DOMAIN_MAX_BOOST);
        entry.last_used_bucket = entry.last_used_bucket.max(current_bucket);
        entry.update_counts.set_legacy_if_empty(entry.updates);
        entry.updates = entry
            .update_counts
            .increment(self.node_id, MAX_SELECTION_COUNT);
        entry.weight_ver = ManualAdjustmentVersion {
            seq: entry.weight_ver.seq.saturating_add(1),
            node_id: self.node_id,
        };
    }

    fn prune_contextual(&mut self) -> bool {
        if self.contextual_entries.len() <= MAX_CONTEXTUAL_ENTRIES {
            return false;
        }
        let remove_count = self.contextual_entries.len() - MAX_CONTEXTUAL_ENTRIES;
        let importance = |entry: &ContextualEntry| -> f32 {
            let weight = entry.weight.abs();
            if weight > 0.0 {
                weight
            } else {
                (entry.updates as f32).ln_1p()
            }
        };
        let mut keys: Vec<(u32, f32, u64)> = self
            .contextual_entries
            .values()
            .map(|entry| (entry.last_used_bucket, importance(entry), entry.key))
            .collect();
        keys.select_nth_unstable_by(remove_count, |left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| left.1.total_cmp(&right.1))
                .then_with(|| left.2.cmp(&right.2))
        });
        for &(_, _, key) in &keys[..remove_count] {
            self.contextual_entries.remove(&key);
        }
        true
    }

    fn prune_new_term_evidence(&mut self) -> bool {
        if self.new_term_evidence.len() <= MAX_NEW_TERM_EVIDENCE {
            return false;
        }
        let remove_count = self.new_term_evidence.len() - MAX_NEW_TERM_EVIDENCE;
        let mut keys: Vec<(u32, u16, u64)> = self
            .new_term_evidence
            .values()
            .map(|entry| (entry.last_used_bucket, entry.observations, entry.key))
            .collect();
        keys.select_nth_unstable(remove_count);
        for &(_, _, key) in &keys[..remove_count] {
            self.new_term_evidence.remove(&key);
        }
        true
    }
}

const fn origin_eviction_rank(origin: TermOrigin) -> u8 {
    match origin {
        TermOrigin::Learned => 0,
        TermOrigin::Imported => 1,
        TermOrigin::Explicit => 2,
    }
}

fn tombstone_beats_term(tomb: TombstoneEntry, term: &UserTerm) -> bool {
    if tomb.deleted_ver.seq == 0 && term.life_ver.seq == 0 {
        return tomb.deleted_at_bucket >= term.last_used_bucket;
    }
    let tomb_ver = if tomb.deleted_ver.seq > 0 {
        tomb.deleted_ver
    } else {
        ManualAdjustmentVersion {
            seq: u64::from(tomb.deleted_at_bucket > 0),
            node_id: [0_u8; 8],
        }
    };
    tomb_ver.cmp_key() >= term.life_ver.cmp_key()
}

fn term_is_suppressed(
    term: &UserTerm,
    tomb: Option<&TombstoneEntry>,
    source_revocations: &BTreeMap<String, ManualAdjustmentVersion>,
) -> bool {
    if tomb.is_some_and(|t| tombstone_beats_term(*t, term)) {
        return true;
    }
    if term.origin == TermOrigin::Imported {
        if let Some(src) = term.source_id.as_deref() {
            if let Some(rev_ver) = source_revocations.get(src) {
                if rev_ver.cmp_key() >= term.life_ver.cmp_key() {
                    return true;
                }
            }
        }
    }
    false
}

fn merge_tombstone_entry(map: &mut BTreeMap<u64, TombstoneEntry>, incoming: TombstoneEntry) -> bool {
    if let Some(existing) = map.get_mut(&incoming.entry_id) {
        let mut changed = false;
        if incoming.deleted_ver.cmp_key() > existing.deleted_ver.cmp_key() {
            existing.deleted_ver = incoming.deleted_ver;
            changed = true;
        }
        if incoming.deleted_at_bucket > existing.deleted_at_bucket {
            existing.deleted_at_bucket = incoming.deleted_at_bucket;
            changed = true;
        }
        changed
    } else {
        map.insert(incoming.entry_id, incoming);
        true
    }
}

fn merge_source_revocation(
    map: &mut BTreeMap<String, ManualAdjustmentVersion>,
    source_id: String,
    incoming: ManualAdjustmentVersion,
) -> bool {
    if let Some(existing) = map.get_mut(&source_id) {
        if incoming.cmp_key() > existing.cmp_key() {
            *existing = incoming;
            true
        } else {
            false
        }
    } else {
        map.insert(source_id, incoming);
        true
    }
}

fn combine_user_terms(mut a: UserTerm, mut b: UserTerm) -> UserTerm {
    a.selection_counts.set_legacy_if_empty(a.selection_count);
    b.selection_counts.set_legacy_if_empty(b.selection_count);
    let canonical_is_a = (origin_priority(a.origin), a.entry_id) <= (origin_priority(b.origin), b.entry_id);
    let (mut winner, other) = if canonical_is_a { (a, b) } else { (b, a) };
    winner
        .selection_counts
        .merge(&other.selection_counts, MAX_SELECTION_COUNT);
    winner.selection_count = winner.selection_counts.total(MAX_SELECTION_COUNT);
    winner.last_used_bucket = winner.last_used_bucket.max(other.last_used_bucket);
    match other
        .manual_adjustment_ver
        .cmp_key()
        .cmp(&winner.manual_adjustment_ver.cmp_key())
    {
        std::cmp::Ordering::Greater => {
            winner.manual_adjustment = other.manual_adjustment;
            winner.manual_adjustment_ver = other.manual_adjustment_ver;
        }
        std::cmp::Ordering::Equal => {
            winner.manual_adjustment = winner.manual_adjustment.max(other.manual_adjustment);
        }
        std::cmp::Ordering::Less => {}
    }
    if other.life_ver.cmp_key() > winner.life_ver.cmp_key() {
        winner.life_ver = other.life_ver;
    }
    winner
}

fn merge_learned_candidate(
    map: &mut BTreeMap<u64, LearnedCandidate>,
    incoming: LearnedCandidate,
) -> bool {
    if let Some(existing) = map.get_mut(&incoming.stable_id) {
        let before = existing.clone();
        existing
            .selection_counts
            .set_legacy_if_empty(existing.selection_count);
        existing
            .selection_counts
            .merge(&incoming.selection_counts, MAX_SELECTION_COUNT);
        existing.selection_count = existing.selection_counts.total(MAX_SELECTION_COUNT);
        existing.last_used_bucket = existing.last_used_bucket.max(incoming.last_used_bucket);
        match incoming
            .manual_adjustment_ver
            .cmp_key()
            .cmp(&existing.manual_adjustment_ver.cmp_key())
        {
            std::cmp::Ordering::Greater => {
                existing.manual_adjustment = incoming.manual_adjustment;
                existing.manual_adjustment_ver = incoming.manual_adjustment_ver;
            }
            std::cmp::Ordering::Equal => {
                existing.manual_adjustment = existing.manual_adjustment.max(incoming.manual_adjustment);
            }
            std::cmp::Ordering::Less => {}
        }
        *existing != before
    } else {
        map.insert(incoming.stable_id, incoming);
        true
    }
}

fn contextual_weight_ord(a: &ContextualEntry, b: &ContextualEntry) -> std::cmp::Ordering {
    let default_ver = ManualAdjustmentVersion::default();
    a.weight_ver
        .cmp_key()
        .cmp(&b.weight_ver.cmp_key())
        .then_with(|| {
            if a.weight_ver == default_ver && b.weight_ver == default_ver {
                a.last_used_bucket.cmp(&b.last_used_bucket)
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .then_with(|| a.weight.total_cmp(&b.weight))
}

fn merge_contextual_entry(
    map: &mut BTreeMap<u64, ContextualEntry>,
    incoming: ContextualEntry,
) -> bool {
    if let Some(existing) = map.get_mut(&incoming.key) {
        let before = existing.clone();
        existing.update_counts.set_legacy_if_empty(existing.updates);
        let incoming_wins_weight = contextual_weight_ord(&incoming, existing).is_gt();
        existing
            .update_counts
            .merge(&incoming.update_counts, MAX_SELECTION_COUNT);
        existing.updates = existing.update_counts.total(MAX_SELECTION_COUNT);
        if incoming_wins_weight {
            existing.weight = incoming.weight;
            existing.weight_ver = incoming.weight_ver;
        }
        existing.last_used_bucket = existing.last_used_bucket.max(incoming.last_used_bucket);
        *existing != before
    } else {
        map.insert(incoming.key, incoming);
        true
    }
}

fn is_han_char(c: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&c) || ('\u{4e00}'..='\u{9fff}').contains(&c)
}

fn is_valid_next_word_token(word: &str) -> bool {
    let count = word.chars().count();
    (1..=NEXT_WORD_MAX_CHARS).contains(&count) && word.chars().all(is_han_char)
}

fn stable_next_word_pair_key(prev_word: &str, next_word: &str) -> u64 {
    let mut buf = Vec::with_capacity(prev_word.len() + next_word.len() + 6);
    buf.extend_from_slice(b"nwp\0");
    buf.extend_from_slice(prev_word.as_bytes());
    buf.push(0);
    buf.extend_from_slice(next_word.as_bytes());
    fnv1a(&buf).max(1)
}

fn validate_next_word_pair_entry(entry: &NextWordPairEntry) -> io::Result<()> {
    if entry.key == 0
        || entry.selection_count > MAX_SELECTION_COUNT
        || !is_valid_next_word_token(&entry.prev_word)
        || !is_valid_next_word_token(&entry.next_word)
        || entry.key != stable_next_word_pair_key(&entry.prev_word, &entry.next_word)
    {
        return Err(invalid("invalid next-word pair entry"));
    }
    Ok(())
}

fn merge_next_word_pair_entry(
    map: &mut BTreeMap<u64, NextWordPairEntry>,
    incoming: NextWordPairEntry,
) -> bool {
    if let Some(existing) = map.get_mut(&incoming.key) {
        let before = existing.clone();
        existing
            .counts
            .set_legacy_if_empty(existing.selection_count);
        existing
            .counts
            .merge(&incoming.counts, MAX_SELECTION_COUNT);
        existing.selection_count = existing.counts.total(MAX_SELECTION_COUNT);
        existing.last_used_bucket = existing.last_used_bucket.max(incoming.last_used_bucket);
        *existing != before
    } else {
        map.insert(incoming.key, incoming);
        true
    }
}

fn next_word_pair_effective_boost(entry: &NextWordPairEntry, current_bucket: u32) -> f32 {
    let age_days = current_bucket.saturating_sub(entry.last_used_bucket) as f32;
    let decay = 0.5_f32.powf(age_days / NEXT_WORD_HALF_LIFE_DAYS);
    let decayed_count = (entry.selection_count as f32) * decay;
    (0.9_f32 * (1.0_f32 + decayed_count).ln()).min(NEXT_WORD_MAX_BOOST)
}

fn merge_new_term_evidence_entry(
    map: &mut BTreeMap<u64, NewTermEvidence>,
    incoming: NewTermEvidence,
) -> bool {
    if let Some(existing) = map.get_mut(&incoming.key) {
        let before = existing.clone();
        existing
            .observation_counts
            .set_legacy_if_empty(u32::from(existing.observations));
        existing
            .observation_counts
            .merge(&incoming.observation_counts, u32::from(u16::MAX));
        existing.observations =
            u16::try_from(existing.observation_counts.total(u32::from(u16::MAX)))
                .unwrap_or(u16::MAX);
        existing.context_mask |= incoming.context_mask;
        existing.last_used_bucket = existing.last_used_bucket.max(incoming.last_used_bucket);
        *existing != before
    } else {
        map.insert(incoming.key, incoming);
        true
    }
}

fn validate_term_input(input: TermInput) -> io::Result<(String, String)> {
    let text = input.text.trim().to_owned();
    if text.is_empty()
        || text.chars().count() > MAX_TERM_CHARS
        || text.chars().any(char::is_control)
    {
        return Err(input_error(
            "user term text is empty, too long, or contains controls",
        ));
    }
    Ok((text, normalize_pinyin(&input.pinyin)?))
}

fn validate_stored_term(entry: &UserTerm) -> io::Result<()> {
    let (text, pinyin) = validate_term_input(TermInput::new(&entry.text, &entry.pinyin))?;
    if text != entry.text
        || pinyin != entry.pinyin
        || entry.entry_id == 0
        || entry.selection_count > MAX_SELECTION_COUNT
        || entry.manual_adjustment.unsigned_abs() > MAX_MANUAL_ADJUSTMENT as u16
    {
        return Err(invalid("invalid stored user term"));
    }
    match entry.origin {
        TermOrigin::Explicit | TermOrigin::Learned if entry.source_id.is_some() => {
            return Err(invalid("explicit term cannot have an import source"));
        }
        TermOrigin::Imported => {
            validate_source_id(
                entry
                    .source_id
                    .as_deref()
                    .ok_or_else(|| invalid("imported term has no source"))?,
            )?;
        }
        TermOrigin::Explicit | TermOrigin::Learned => {}
    }
    let source = entry.source_id.as_deref().unwrap_or("");
    let kind = match entry.origin {
        TermOrigin::Explicit => "explicit",
        TermOrigin::Learned => "learned",
        TermOrigin::Imported => "imported",
    };
    if stable_entry_id(kind, source, &entry.text, &entry.pinyin) != entry.entry_id {
        return Err(invalid("stored user term stable ID mismatch"));
    }
    Ok(())
}

fn validate_new_term_evidence(entry: &NewTermEvidence) -> io::Result<()> {
    let pinyin = normalize_pinyin(&entry.pinyin)?;
    if entry.key == 0
        || entry.text.chars().count() < 2
        || entry.text.chars().count() > NEW_TERM_MAX_CHARS
        || !entry.text.chars().all(is_cjk)
        || pinyin != entry.pinyin
        || !(2..=NEW_TERM_MAX_CHARS).contains(&pinyin.split_ascii_whitespace().count())
        || stable_entry_id("learned", "", &entry.text, &entry.pinyin) != entry.key
    {
        return Err(invalid("invalid new-term evidence entry"));
    }
    Ok(())
}

fn is_cjk(character: char) -> bool {
    matches!(character as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
}

fn is_low_information_context_anchor(character: char) -> bool {
    matches!(
        character,
        '一' | '不'
            | '了'
            | '的'
            | '地'
            | '得'
            | '是'
            | '在'
            | '有'
            | '和'
            | '与'
            | '或'
            | '这'
            | '那'
            | '我'
            | '你'
            | '他'
            | '她'
            | '它'
            | '为'
            | '就'
            | '都'
            | '也'
    )
}

fn normalize_pinyin(value: &str) -> io::Result<String> {
    if value.len() > MAX_PINYIN_BYTES {
        return Err(input_error("pinyin exceeds byte limit"));
    }
    let syllables = value
        .split_ascii_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>();
    if syllables.is_empty()
        || syllables.len() > MAX_PINYIN_SYLLABLES
        || syllables.iter().any(|syllable| {
            syllable.is_empty() || !syllable.bytes().all(|byte| byte.is_ascii_lowercase())
        })
    {
        return Err(input_error(
            "pinyin must contain bounded lowercase ASCII syllables",
        ));
    }
    Ok(syllables.join(" "))
}

fn validate_source_id(value: &str) -> io::Result<()> {
    if value.is_empty()
        || value.len() > MAX_SOURCE_ID_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'/'))
    {
        return Err(input_error("invalid import source ID"));
    }
    Ok(())
}

fn learned_score(entry: &LearnedCandidate) -> f32 {
    learned_selection_score(entry.selection_count) + f32::from(entry.manual_adjustment) / 10.0
}

fn learned_selection_score(selection_count: u32) -> f32 {
    (selection_count >= GLOBAL_CANDIDATE_MIN_SELECTIONS)
        .then(|| (selection_count - GLOBAL_CANDIDATE_MIN_SELECTIONS + 1) as f32)
        .map_or(0.0, f32::ln_1p)
        .min(GLOBAL_CANDIDATE_MAX_BOOST)
}

fn contextual_effective_weight(entry: &ContextualEntry, current_bucket: u32) -> f32 {
    let elapsed = current_bucket.saturating_sub(entry.last_used_bucket) as f32;
    entry.weight * 2.0_f32.powf(-elapsed / CONTEXTUAL_HALF_LIFE_DAYS)
}

fn global_domain_effective_weight(entry: &ContextualEntry, current_bucket: u32) -> f32 {
    let elapsed = current_bucket.saturating_sub(entry.last_used_bucket) as f32;
    entry.weight * 2.0_f32.powf(-elapsed / GLOBAL_DOMAIN_HALF_LIFE_DAYS)
}

const DOMAIN_SEEDS: &[(&str, &[&str])] = &[
    (
        "software",
        &[
            "代码",
            "程序",
            "编程",
            "开发",
            "软件",
            "接口",
            "函数",
            "变量",
            "线程",
            "进程",
            "分支",
            "提交",
            "合并",
            "编译",
            "构建",
            "部署",
            "数据库",
            "缓存",
            "请求",
            "响应",
            "模块",
            "对象",
            "字段",
            "参数",
            "异常",
            "日志",
            "测试",
            "脚本",
            "仓库",
            "依赖",
            "版本",
            "算法",
            "模型",
            "系统",
        ],
    ),
    (
        "office",
        &[
            "会议", "汇报", "文档", "表格", "审批", "合同", "计划", "进度", "预算", "客户", "邮件",
            "报表", "发票", "排期", "纪要",
        ],
    ),
    (
        "finance",
        &[
            "银行", "账户", "交易", "金额", "利率", "贷款", "基金", "股票", "债券", "财务", "充值",
            "结算",
        ],
    ),
    (
        "medical",
        &[
            "患者", "医院", "医生", "治疗", "诊断", "药物", "手术", "症状", "检查", "处方", "病历",
        ],
    ),
    (
        "literature",
        &[
            "小说", "诗歌", "章节", "人物", "故事", "江湖", "剑客", "姑娘", "公子", "朝廷", "门派",
        ],
    ),
    (
        "gaming",
        &[
            "游戏", "玩家", "关卡", "角色", "技能", "装备", "副本", "公会", "战队", "赛季", "掉落",
        ],
    ),
];

fn text_domain_features(text: &str) -> Vec<(&'static str, f32)> {
    domain_features(text, MAX_TERM_CHARS)
}

fn domain_features(text: &str, maximum_characters: usize) -> Vec<(&'static str, f32)> {
    if text.is_empty()
        || text.chars().count() > maximum_characters
        || text.chars().any(char::is_control)
    {
        return Vec::new();
    }
    DOMAIN_SEEDS
        .iter()
        .filter_map(|(domain, seeds)| {
            let matches = seeds.iter().filter(|seed| text.contains(**seed)).count();
            (matches > 0).then_some((*domain, (matches as f32 * 0.5).clamp(0.5, 1.0)))
        })
        .collect()
}

fn global_domain_key(domain: &str) -> u64 {
    let mut bytes = b"CNIME|global-domain|v1|".to_vec();
    bytes.extend_from_slice(domain.as_bytes());
    fnv1a(&bytes)
}

fn choice_key(stable_id: u64, with_context: bool) -> u64 {
    let mut bytes = b"CNIME|choice|v1|".to_vec();
    bytes.push(u8::from(with_context));
    bytes.extend_from_slice(&stable_id.to_le_bytes());
    fnv1a(&bytes)
}

fn subword_choice_key(stable_id: u64) -> u64 {
    let mut bytes = b"CNIME|subword-choice|v1|".to_vec();
    bytes.extend_from_slice(&stable_id.to_le_bytes());
    fnv1a(&bytes)
}

fn compact_contextual_pinyin(raw_pinyin: &str) -> Option<std::borrow::Cow<'_, str>> {
    if raw_pinyin.is_empty() || raw_pinyin.len() > MAX_PINYIN_BYTES {
        return None;
    }
    if raw_pinyin.bytes().all(|byte| byte.is_ascii_lowercase()) {
        return Some(std::borrow::Cow::Borrowed(raw_pinyin));
    }
    let bytes = raw_pinyin.as_bytes();
    if matches!(bytes.first(), Some(b'\'' | b'-')) {
        return None;
    }
    let mut letters = String::with_capacity(raw_pinyin.len());
    let mut prev_sep = false;
    for &byte in bytes {
        if byte.is_ascii_lowercase() {
            letters.push(byte as char);
            prev_sep = false;
        } else if matches!(byte, b'\'' | b'-') && !prev_sep {
            prev_sep = true;
        } else {
            return None;
        }
    }
    (!letters.is_empty()).then_some(std::borrow::Cow::Owned(letters))
}

fn valid_contextual_input(context: &str, raw_pinyin: &str, candidate_text: &str) -> bool {
    context.chars().count() <= MAX_CONTEXT_CHARS
        && !raw_pinyin.is_empty()
        && raw_pinyin.len() <= MAX_PINYIN_BYTES
        && raw_pinyin.bytes().all(|byte| byte.is_ascii_lowercase())
        && !candidate_text.is_empty()
        && candidate_text.chars().count() <= MAX_TERM_CHARS
        && !candidate_text.chars().any(char::is_control)
}

fn contextual_feature_keys_v1(context: &str, raw_pinyin: &str, candidate_text: &str) -> Vec<u64> {
    let characters = context.chars().collect::<Vec<_>>();
    let candidate_id = stable_entry_id("contextual", "", candidate_text, raw_pinyin);
    [1_usize, 2, 3, 4, 6, 8]
        .into_iter()
        .filter(|length| characters.len() >= *length)
        .map(|length| {
            let suffix = characters[characters.len() - length..]
                .iter()
                .collect::<String>();
            let mut bytes = Vec::with_capacity(raw_pinyin.len() + suffix.len() + 10);
            bytes.extend_from_slice(raw_pinyin.as_bytes());
            bytes.push(0x1f);
            bytes.extend_from_slice(suffix.as_bytes());
            bytes.push(0x1f);
            bytes.extend_from_slice(&candidate_id.to_le_bytes());
            fnv1a(&bytes)
        })
        .collect()
}

fn contextual_feature_keys_v2(
    context: &str,
    semantic_tokens: &[String],
    raw_pinyin: &str,
    candidate_text: &str,
) -> Vec<u64> {
    let candidate_id = stable_entry_id("contextual", "", candidate_text, raw_pinyin);
    let context_features = ContextFeaturesV2::extract(context);
    let mut signatures = BTreeSet::<(&'static str, String)>::new();
    for suffix in semantic_token_suffixes(semantic_tokens) {
        signatures.insert(("semantic", suffix));
    }
    for suffix in context_features
        .unit_suffixes()
        .into_iter()
        .filter(|suffix| (2..=4).contains(&suffix.split('\u{1f}').count()))
    {
        signatures.insert(("unit", suffix));
    }
    signatures
        .into_iter()
        .map(|(kind, suffix)| {
            let mut bytes = b"CNIME|contextual|v2|".to_vec();
            bytes.extend_from_slice(kind.as_bytes());
            bytes.push(0x1f);
            bytes.extend_from_slice(raw_pinyin.as_bytes());
            bytes.push(0x1f);
            bytes.extend_from_slice(suffix.as_bytes());
            bytes.push(0x1f);
            bytes.extend_from_slice(&candidate_id.to_le_bytes());
            fnv1a(&bytes)
        })
        .collect()
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    if hash == 0 { 1 } else { hash }
}

const fn origin_priority(origin: TermOrigin) -> u8 {
    match origin {
        TermOrigin::Explicit => 0,
        TermOrigin::Learned => 1,
        TermOrigin::Imported => 2,
    }
}

fn sort_ranked_user_terms(results: &mut [RankedUserTerm]) {
    results.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| {
                origin_priority(left.entry.origin).cmp(&origin_priority(right.entry.origin))
            })
            .then_with(|| left.entry.text.cmp(&right.entry.text))
            .then_with(|| left.entry.entry_id.cmp(&right.entry.entry_id))
    });
}

fn insert_sorted_id(index: &mut BTreeMap<String, Vec<u64>>, key: &str, entry_id: u64) {
    let bucket = index.entry(key.to_owned()).or_default();
    if let Err(pos) = bucket.binary_search(&entry_id) {
        bucket.insert(pos, entry_id);
    }
}

fn remove_sorted_id(index: &mut BTreeMap<String, Vec<u64>>, key: &str, entry_id: u64) {
    let empty = if let Some(bucket) = index.get_mut(key) {
        bucket.retain(|&id| id != entry_id);
        bucket.is_empty()
    } else {
        false
    };
    if empty {
        index.remove(key);
    }
}

const fn ascii_letter_to_t9_digit(byte: u8) -> Option<u8> {
    match byte.to_ascii_lowercase() {
        b'a' | b'b' | b'c' => Some(b'2'),
        b'd' | b'e' | b'f' => Some(b'3'),
        b'g' | b'h' | b'i' => Some(b'4'),
        b'j' | b'k' | b'l' => Some(b'5'),
        b'm' | b'n' | b'o' => Some(b'6'),
        b'p' | b'q' | b'r' | b's' => Some(b'7'),
        b't' | b'u' | b'v' => Some(b'8'),
        b'w' | b'x' | b'y' | b'z' => Some(b'9'),
        _ => None,
    }
}

fn pinyin_t9_keys(pinyin: &str) -> (Option<String>, Option<String>) {
    let mut full = String::with_capacity(pinyin.len());
    let mut jianpin = String::new();
    let mut syllable_count = 0_usize;
    for syl in pinyin.split_ascii_whitespace() {
        let mut first_digit = None;
        for b in syl.bytes() {
            let Some(d) = ascii_letter_to_t9_digit(b) else {
                return (None, None);
            };
            full.push(char::from(d));
            if first_digit.is_none() {
                first_digit = Some(char::from(d));
            }
        }
        if let Some(ch) = first_digit {
            jianpin.push(ch);
            syllable_count += 1;
        }
    }
    let full_opt = (!full.is_empty()).then_some(full);
    let jp_opt = (syllable_count >= 2).then_some(jianpin);
    (full_opt, jp_opt)
}

fn parse_t9_query_key(
    digits: &str,
    locked_syllables: &[String],
) -> Option<(Vec<String>, String, Vec<usize>, usize)> {
    let mut clean_locked = Vec::with_capacity(locked_syllables.len());
    let mut full_digits = String::with_capacity(digits.len() + locked_syllables.len() * 4);
    for token in locked_syllables {
        let clean: String = token
            .bytes()
            .filter_map(|b| {
                let lower = b.to_ascii_lowercase();
                lower.is_ascii_lowercase().then_some(char::from(lower))
            })
            .collect();
        if clean.is_empty() {
            continue;
        }
        for b in clean.bytes() {
            full_digits.push(char::from(ascii_letter_to_t9_digit(b)?));
        }
        clean_locked.push(clean);
    }
    let mut forced_boundaries = Vec::new();
    let mut rem_digits_len = 0_usize;
    let mut last_was_sep = false;
    for b in digits.bytes() {
        match b {
            b'2'..=b'9' => {
                full_digits.push(char::from(b));
                rem_digits_len += 1;
                last_was_sep = false;
            }
            b'\'' | b'1' => {
                if rem_digits_len > 0 && !last_was_sep {
                    forced_boundaries.push(rem_digits_len);
                    last_was_sep = true;
                }
            }
            b' ' | b'\t' => {}
            _ => return None,
        }
    }
    if full_digits.is_empty() {
        return None;
    }
    Some((clean_locked, full_digits, forced_boundaries, rem_digits_len))
}

fn t9_entry_matches_locked_and_boundaries(
    pinyin: &str,
    clean_locked: &[String],
    forced_boundaries: &[usize],
    remaining_digits_len: usize,
) -> bool {
    let syls: Vec<&str> = pinyin.split_ascii_whitespace().collect();
    if clean_locked.len() > syls.len() {
        return false;
    }
    for (lock, syl) in clean_locked.iter().zip(&syls) {
        if *syl != lock.as_str() {
            return false;
        }
    }
    if forced_boundaries.is_empty() {
        return true;
    }
    let mut cum = 0_usize;
    let mut valid_ends = Vec::with_capacity(syls.len().saturating_sub(clean_locked.len()));
    for syl in &syls[clean_locked.len()..] {
        cum += syl.len();
        valid_ends.push(cum);
    }
    forced_boundaries
        .iter()
        .all(|&b| b == remaining_digits_len || valid_ends.contains(&b))
}

/// Locked-token matcher for T9 jianpin queries: aligns with `ime-lexicon`'s sidebar locking by
/// matching 1-letter initials (`"a"`, `"x"`, `"q"`, ...) and digraph initials (`"zh"`, `"ch"`,
/// `"sh"`) as syllable prefixes while requiring exact equality for full multi-letter syllables.
fn t9_jianpin_matches_locked(pinyin: &str, clean_locked: &[String]) -> bool {
    let syls: Vec<&str> = pinyin.split_ascii_whitespace().collect();
    if clean_locked.len() > syls.len() {
        return false;
    }
    for (lock, syl) in clean_locked.iter().zip(&syls) {
        let is_initial = lock.len() == 1 || matches!(lock.as_str(), "zh" | "ch" | "sh");
        let matched = if is_initial {
            syl.starts_with(lock.as_str())
        } else {
            *syl == lock.as_str()
        };
        if !matched {
            return false;
        }
    }
    true
}

fn stable_entry_id(kind: &str, source: &str, text: &str, pinyin: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in kind
        .bytes()
        .chain([0])
        .chain(source.bytes())
        .chain([0])
        .chain(text.bytes())
        .chain([0])
        .chain(pinyin.bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    if hash == 0 { 1 } else { hash }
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

fn invalid(error: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

fn input_error(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_and_imported_terms_are_immediate_and_revocable() {
        let mut data = UserData::default();
        let explicit = data
            .add_explicit(TermInput::new("星河计划", "xing he ji hua"))
            .unwrap();
        assert_eq!(
            data.query("XING HE JI HUA", 8, false).unwrap()[0]
                .entry
                .entry_id,
            explicit
        );

        assert_eq!(
            data.replace_import_source(
                "contacts/work",
                vec![
                    TermInput::new("曹山", "cao shan"),
                    TermInput::new("曹珊", "cao shan"),
                ],
            )
            .unwrap(),
            2
        );
        assert_eq!(data.query("cao shan", 8, false).unwrap().len(), 2);
        assert_eq!(data.revoke_source("contacts/work"), 2);
        assert!(data.query("cao shan", 8, false).unwrap().is_empty());
        assert_eq!(data.term_count(), 1);
    }

    #[test]
    fn learning_private_disable_delete_and_clear_are_immediate() {
        let mut data = UserData::default();
        let id = data
            .add_explicit(TermInput::new("星河计划", "xing he ji hua"))
            .unwrap();
        assert_eq!(
            data.record_term_selection(id, 7, true),
            LearningOutcome::SuppressedPrivate
        );
        data.set_learning_enabled(false);
        assert_eq!(
            data.record_candidate_selection(42, 8, false),
            LearningOutcome::SuppressedDisabled
        );
        data.set_learning_enabled(true);
        assert_eq!(
            data.record_candidate_selection(42, 9, false),
            LearningOutcome::Updated
        );
        assert_eq!(
            data.candidate_boost(42, false),
            0.0,
            "one selection is local evidence, not a global preference"
        );
        assert_eq!(
            data.record_candidate_selection(42, 10, false),
            LearningOutcome::Updated
        );
        assert!(data.candidate_boost(42, false) > 0.0);
        assert_eq!(data.candidate_boost(42, true), 0.0);
        data.clear_learned();
        assert_eq!(data.candidate_boost(42, false), 0.0);
        assert!(data.remove_term(id));
        assert!(data.query("xing he ji hua", 8, false).unwrap().is_empty());
    }

    #[test]
    fn manual_view_keeps_explicit_and_imported_terms_but_not_learning() {
        let mut data = UserData::default();
        data.add_explicit(TermInput::new("星河计划", "xing he ji hua"))
            .unwrap();
        data.replace_import_source(
            "test",
            vec![TermInput::new("星河工程", "xing he gong cheng")],
        )
        .unwrap();
        data.record_candidate_selection(42, 7, false);
        data.record_candidate_selection(42, 7, false);
        let manual = data.manual_dictionary_snapshot();
        assert!(!manual.learning_enabled());
        assert_eq!(manual.query("xing he ji hua", 5, false).unwrap().len(), 1);
        assert_eq!(
            manual.query("xing he gong cheng", 5, false).unwrap().len(),
            1
        );
        assert_eq!(manual.candidate_boost_at(42, 7, false), 0.0);
        assert_eq!(manual.learned_candidate_count(), 0);
        assert!(data.candidate_boost_at(42, 7, false) > 0.0);
    }

    #[test]
    fn derived_pinyin_index_survives_import_replace_delete_and_snapshot_without_schema_changes() {
        let mut data = UserData::default();
        let id = data.add_explicit(TermInput::new("甲乙", "jia yi")).unwrap();
        data.replace_import_source(
            "test",
            vec![
                TermInput::new("甲衣", "jia yi"),
                TermInput::new("乙甲", "yi jia"),
            ],
        )
        .unwrap();
        assert_eq!(data.query("jia yi", 8, false).unwrap().len(), 2);
        data.replace_import_source("test", vec![TermInput::new("甲意", "jia yi")])
            .unwrap();
        assert!(data.query("yi jia", 8, false).unwrap().is_empty());
        data.remove_term(id);
        assert_eq!(
            data.query("jia yi", 8, false).unwrap()[0].entry.text,
            "甲意"
        );
        let bytes = data.encode_snapshot().unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("pinyin_index"));
        assert_eq!(data, UserData::decode_snapshot(&bytes).unwrap());
        data.revoke_source("test");
        assert!(data.query("jia yi", 8, false).unwrap().is_empty());
    }

    #[test]
    fn undo_learning_preserves_subsequent_manual_edits_and_switch() {
        let mut data = UserData::default();
        let removed = data.add_explicit(TermInput::new("甲乙", "jia yi")).unwrap();
        let before = data.clone();
        data.record_candidate_selection(42, 8, false);
        data.add_explicit(TermInput::new("星河计划", "xing he ji hua"))
            .unwrap();
        data.remove_term(removed);
        data.set_learning_enabled(false);
        data.restore_learning_from(&before);
        assert_eq!(data.learned_candidate_count(), 0);
        assert!(data.query("jia yi", 5, false).unwrap().is_empty());
        assert_eq!(data.query("xing he ji hua", 5, false).unwrap().len(), 1);
        assert!(!data.learning_enabled());
        assert_eq!(
            UserData::decode_snapshot(&data.encode_snapshot().unwrap()).unwrap(),
            data
        );
    }

    #[test]
    fn snapshot_round_trip_and_corruption_are_bounded() {
        let mut data = UserData::default();
        let id = data
            .add_explicit(TermInput::new("星河计划", "xing he ji hua"))
            .unwrap();
        assert_eq!(
            data.record_term_selection(id, 17, false),
            LearningOutcome::Updated
        );
        data.record_candidate_selection(42, 18, false);
        let bytes = data.encode_snapshot().unwrap();
        assert_eq!(UserData::decode_snapshot(&bytes).unwrap(), data);

        let mut corrupted = bytes;
        let last = corrupted.len() - 1;
        corrupted[last] ^= 0x5a;
        assert!(UserData::decode_snapshot(&corrupted).is_err());
        assert!(UserData::decode_snapshot(b"short").is_err());
    }

    #[test]
    fn normalization_limits_and_atomic_import_validation_hold() {
        let mut data = UserData::default();
        data.replace_import_source("contacts", vec![TermInput::new("曹山", "cao shan")])
            .unwrap();
        assert!(
            data.replace_import_source("contacts", vec![TermInput::new("bad", "cao-shan")],)
                .is_err()
        );
        assert_eq!(data.query("cao shan", 8, false).unwrap().len(), 1);
        assert!(data.add_explicit(TermInput::new("", "xing he")).is_err());
    }

    #[test]
    fn candidate_choices_are_counted_per_context_class_decayed_and_snapshot_safe() {
        let mut data = UserData::default();
        for _ in 0..2 {
            assert_eq!(
                data.record_candidate_choice(7, true, 10, false),
                LearningOutcome::Updated
            );
        }
        assert_eq!(data.candidate_choice_count(7, true, 10, false), 2.0);
        assert_eq!(data.candidate_choice_count(7, false, 10, false), 0.0);
        assert!((data.candidate_choice_count(7, true, 100, false) - 1.0).abs() < 1e-6);
        assert_eq!(data.candidate_choice_count(7, true, 10, true), 0.0);
        assert_eq!(
            data.record_candidate_choice(7, true, 10, true),
            LearningOutcome::SuppressedPrivate
        );
        assert_eq!(
            data.record_candidate_choice(0, true, 10, false),
            LearningOutcome::UnknownEntry
        );
        // The counters are ordinary contextual entries: the snapshot schema is unchanged, and
        // no contextual feature reads them as a ranking weight.
        let restored = UserData::decode_snapshot(&data.encode_snapshot().unwrap()).unwrap();
        assert_eq!(restored.candidate_choice_count(7, true, 10, false), 2.0);
        assert_eq!(restored.learned_candidate_count(), 0);
        data.set_learning_enabled(false);
        assert_eq!(data.candidate_choice_count(7, true, 10, false), 0.0);
        assert_eq!(
            data.record_candidate_choice(7, true, 10, false),
            LearningOutcome::SuppressedDisabled
        );
        data.set_learning_enabled(true);
        data.clear_learned();
        assert_eq!(data.candidate_choice_count(7, true, 10, false), 0.0);
    }

    #[test]
    fn contextual_residual_is_suffix_scoped_decayed_and_snapshot_safe() {
        let mut data = UserData::default();
        assert_eq!(
            data.record_contextual_correction(10, "这里有不同的", "mao", "猫", "冒", false),
            LearningOutcome::Updated
        );
        let selected = data.contextual_candidate_boost(10, "这里有不同的", "mao", "猫", false);
        let rejected = data.contextual_candidate_boost(10, "这里有不同的", "mao", "冒", false);
        assert!(selected > 0.0);
        assert!(rejected < 0.0);
        assert_eq!(
            data.contextual_candidate_boost(10, "完全无关", "mao", "猫", false),
            0.0
        );
        assert!(data.contextual_candidate_boost(40, "这里有不同的", "mao", "猫", false) < selected);
        let restored = UserData::decode_snapshot(&data.encode_snapshot().unwrap()).unwrap();
        assert_eq!(
            restored.contextual_entry_count(),
            data.contextual_entry_count()
        );
        assert_eq!(
            restored.contextual_candidate_boost(10, "这里有不同的", "mao", "猫", false),
            selected
        );
    }

    #[test]
    fn contextual_v2_generalizes_token_boundaries_and_reads_legacy_keys() {
        let mut data = UserData::default();
        let learned_tokens = ["这种", "方案", "优势"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(
            data.record_contextual_correction_with_tokens(
                10,
                "这种方案/优势",
                &learned_tokens,
                "youshixuyao",
                "优势需要",
                "有时需要",
                false,
            ),
            LearningOutcome::Updated
        );
        let similar_tokens = ["这个", "方案", "优势"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert!(
            data.contextual_candidate_boost_with_tokens(
                10,
                "这个方案，优势",
                &similar_tokens,
                "youshixuyao",
                "优势需要",
                false,
            ) > 0.0
        );
        assert_eq!(
            data.contextual_candidate_boost_with_tokens(
                10,
                "完全无关",
                &["完全".to_owned(), "无关".to_owned()],
                "youshixuyao",
                "优势需要",
                false,
            ),
            0.0
        );

        let mut legacy = UserData::default();
        for key in contextual_feature_keys_v1("旧版精确后缀", "ceshi", "测试") {
            legacy.update_contextual_key(key, 10, CONTEXTUAL_LEARNING_RATE);
        }
        assert!(
            legacy.contextual_candidate_boost(10, "旧版精确后缀", "ceshi", "测试", false) > 0.0
        );
    }

    #[test]
    fn global_domain_profile_requires_repetition_is_bounded_and_snapshot_safe() {
        let mut data = UserData::default();
        for bucket in 10..12 {
            assert_eq!(
                data.record_global_domain_selection(bucket, "编译代码", false),
                LearningOutcome::Updated
            );
        }
        assert_eq!(
            data.global_domain_candidate_boost(12, "接口参数", false),
            0.0,
            "one-off domain evidence must not affect ranking"
        );
        data.record_global_domain_selection(12, "线程调试", false);
        let software = data.global_domain_candidate_boost(12, "接口参数", false);
        assert!(software > 0.0);
        assert_eq!(
            data.global_domain_candidate_boost(12, "会议纪要", false),
            0.0
        );
        assert!(software <= GLOBAL_DOMAIN_MAX_BOOST);
        assert!(data.global_domain_candidate_boost(400, "接口参数", false) < software);
        assert_eq!(
            data.record_global_domain_selection(12, "数据库事务", true),
            LearningOutcome::SuppressedPrivate
        );

        let restored = UserData::decode_snapshot(&data.encode_snapshot().unwrap()).unwrap();
        assert_eq!(
            restored.global_domain_candidate_boost(12, "接口参数", false),
            software
        );
        assert!(
            data.context_domain_candidate_boost("软件开发", "对象", false) > 0.0,
            "current visible software context should align a software candidate immediately"
        );
        assert_eq!(
            data.context_domain_candidate_boost("软件开发", "对像", false),
            0.0
        );
        assert_eq!(
            data.context_domain_candidate_boost("软件开发", "对象", true),
            0.0
        );
        assert!(
            data.context_surface_candidate_boost("这个选项", "选一", false) > 0.0,
            "an immediate lexical-head echo should align an existing candidate"
        );
        assert_eq!(
            data.context_surface_candidate_boost("这个选项", "悬疑", false),
            0.0
        );
        assert_eq!(
            data.context_surface_candidate_boost("这个选项", "选一", true),
            0.0
        );
    }

    #[test]
    fn composed_new_term_requires_repeated_distinct_context_evidence() {
        let mut data = UserData::default();
        assert_eq!(
            data.record_new_term_evidence(
                10,
                "第一篇文章的上下文",
                "星河编译",
                "xing he bian yi",
                true,
                false,
            ),
            LearningOutcome::Updated
        );
        assert!(data.query("xing he bian yi", 8, false).unwrap().is_empty());
        data.record_new_term_evidence(
            11,
            "第二个不同的上下文",
            "星河编译",
            "xing he bian yi",
            true,
            false,
        );
        assert!(data.query("xing he bian yi", 8, false).unwrap().is_empty());
        data.record_new_term_evidence(
            12,
            "第一篇文章的上下文",
            "星河编译",
            "xing he bian yi",
            true,
            false,
        );
        let learned = data.query("xing he bian yi", 8, false).unwrap();
        assert_eq!(learned.len(), 1);
        assert_eq!(learned[0].entry.origin, TermOrigin::Learned);
        assert_eq!(data.new_term_evidence_count(), 1);

        let restored = UserData::decode_snapshot(&data.encode_snapshot().unwrap()).unwrap();
        assert_eq!(
            restored.query("xing he bian yi", 8, false).unwrap().len(),
            1
        );
        data.clear_learned();
        assert!(data.query("xing he bian yi", 8, false).unwrap().is_empty());
        assert_eq!(data.new_term_evidence_count(), 0);
    }

    #[test]
    fn composed_term_is_learned_on_first_use_and_cleared_with_learning() {
        let mut data = UserData::default();
        assert_eq!(
            data.record_composed_term(20, "试册", "shi ce", false),
            LearningOutcome::Updated
        );
        let learned = data.query("shi ce", 8, false).unwrap();
        assert_eq!(learned.len(), 1);
        assert_eq!(learned[0].entry.text, "试册");
        assert_eq!(learned[0].entry.origin, TermOrigin::Learned);
        assert_eq!(learned[0].entry.selection_count, 1);

        assert_eq!(
            data.record_composed_term(21, "试册", "shi ce", false),
            LearningOutcome::Updated
        );
        assert_eq!(
            data.query("shi ce", 8, false).unwrap()[0]
                .entry
                .selection_count,
            2
        );
        assert_eq!(
            data.term_count(),
            1,
            "a repeat counts, it does not duplicate"
        );

        let restored = UserData::decode_snapshot(&data.encode_snapshot().unwrap()).unwrap();
        assert_eq!(restored.query("shi ce", 8, false).unwrap().len(), 1);
        assert!(
            data.manual_dictionary_snapshot()
                .query("shi ce", 8, false)
                .unwrap()
                .is_empty(),
            "with learning off, a learned word is not offered"
        );
        data.clear_learned();
        assert!(data.query("shi ce", 8, false).unwrap().is_empty());
    }

    #[test]
    fn composed_terms_need_han_words_with_one_syllable_per_character() {
        let mut data = UserData::default();
        for (text, pinyin) in [
            ("试", "shi"),
            ("试册", "shi"),
            ("试册", "shi ce la"),
            ("试A", "shi a"),
            (
                "这是一个很长的拼出来的句子",
                "zhe shi yi ge hen chang de pin chu lai de ju zi",
            ),
        ] {
            assert_eq!(
                data.record_composed_term(1, text, pinyin, false),
                LearningOutcome::UnknownEntry,
                "{text} {pinyin}"
            );
        }
        assert_eq!(
            data.record_composed_term(1, "试册", "shi ce", true),
            LearningOutcome::SuppressedPrivate
        );
        data.set_learning_enabled(false);
        assert_eq!(
            data.record_composed_term(1, "试册", "shi ce", false),
            LearningOutcome::SuppressedDisabled
        );
        assert_eq!(data.term_count(), 0);
    }

    #[test]
    fn contextual_learning_normalizes_syllable_separators_across_raw_pinyin() {
        let mut data = UserData::default();
        assert_eq!(
            data.record_contextual_correction_with_tokens(
                10,
                "我想",
                &[],
                "xian'gaizhege",
                "线改这个",
                "先改这个",
                false,
            ),
            LearningOutcome::Updated
        );
        let boost_unseparated = data.contextual_candidate_boost_with_tokens(
            10,
            "我想",
            &[],
            "xiangaizhege",
            "线改这个",
            false,
        );
        let boost_separated = data.contextual_candidate_boost_with_tokens(
            10,
            "我想",
            &[],
            "xian'gaizhege",
            "线改这个",
            false,
        );
        assert!(boost_unseparated > 0.0);
        assert!((boost_unseparated - boost_separated).abs() < 1e-6);
    }

    #[test]
    fn crdt_gcounter_accumulates_idempotently_across_devices() {
        let mut phone = UserData::default();
        phone.set_node_id(derive_node_id(b"phone-device-id"));
        let mut pc = UserData::default();
        pc.set_node_id(derive_node_id(b"pc-device-id"));

        let id_phone = phone.add_explicit(TermInput::new("星河算力", "xing he suan li")).unwrap();
        let id_pc = pc.add_explicit(TermInput::new("星河算力", "xing he suan li")).unwrap();
        assert_eq!(id_phone, id_pc);

        for _ in 0..5 {
            assert_eq!(phone.record_term_selection(id_phone, 100, false), LearningOutcome::Updated);
            assert_eq!(pc.record_term_selection(id_pc, 101, false), LearningOutcome::Updated);
            assert_eq!(phone.record_candidate_selection(999, 100, false), LearningOutcome::Updated);
            assert_eq!(pc.record_candidate_selection(999, 101, false), LearningOutcome::Updated);
        }

        let phone_chunks = phone.export_sync_chunks(0, 64 * 1024).unwrap();
        let pc_chunks = pc.export_sync_chunks(0, 64 * 1024).unwrap();

        assert!(pc.apply_sync_chunks(&phone_chunks).unwrap());
        assert!(phone.apply_sync_chunks(&pc_chunks).unwrap());
        // Repeated sync must remain strictly idempotent.
        assert!(!pc.apply_sync_chunks(&phone_chunks).unwrap());
        assert!(!phone.apply_sync_chunks(&pc_chunks).unwrap());

        let pc_term = &pc.query("xing he suan li", 4, false).unwrap()[0].entry;
        let phone_term = &phone.query("xing he suan li", 4, false).unwrap()[0].entry;
        assert_eq!(pc_term.selection_count, 10);
        assert_eq!(phone_term.selection_count, 10);
        assert_eq!(pc.candidate_boost_at(999, 101, false), phone.candidate_boost_at(999, 101, false));
    }

    #[test]
    fn crdt_clear_epoch_and_tombstones_prevent_resurrection_and_converge_under_any_order() {
        let mut a = UserData::default();
        a.set_node_id(derive_node_id(b"node-a"));
        let mut b = UserData::default();
        b.set_node_id(derive_node_id(b"node-b"));
        let mut c = UserData::default();
        c.set_node_id(derive_node_id(b"node-c"));

        // Clear epoch blocks stale learning from resurrecting.
        let exp_id = a.add_explicit(TermInput::new("量子协程", "liang zi xie cheng")).unwrap();
        a.record_term_selection(exp_id, 50, false);
        a.record_candidate_selection(777, 50, false);
        a.record_candidate_selection(777, 50, false);
        b.merge_crdt(&a);
        a.clear_learned();
        assert_eq!(a.clear_epoch(), 1);
        b.merge_crdt(&a);
        assert_eq!(b.clear_epoch(), 1);
        assert_eq!(b.learned_candidate_count(), 0);
        assert_eq!(b.query("liang zi xie cheng", 4, false).unwrap()[0].entry.selection_count, 0);

        // Removing a term propagates tombstone across devices.
        assert!(a.remove_term_at(exp_id, 51));
        b.merge_crdt(&a);
        assert!(b.query("liang zi xie cheng", 4, false).unwrap().is_empty());

        // Commutative & associative convergence across 3 nodes + deterministic eviction.
        for (node, bucket, tag) in [(&mut a, 10_u32, "甲"), (&mut b, 20_u32, "乙"), (&mut c, 30_u32, "丙")] {
            node.record_composed_term(bucket, &format!("{tag}词"), "ci ci", false);
            node.record_composed_term(bucket + 1, &format!("{tag}二"), "er er", false);
        }
        let mut ab_c = a.clone();
        ab_c.merge_crdt(&b);
        ab_c.merge_crdt(&c);
        ab_c.prune_terms_to(3);

        let mut c_ba = c.clone();
        c_ba.merge_crdt(&b);
        c_ba.merge_crdt(&a);
        c_ba.prune_terms_to(3);

        assert_eq!(ab_c.encode_snapshot().unwrap(), {
            let mut copy = c_ba.clone();
            copy.set_node_id(ab_c.node_id());
            copy.encode_snapshot().unwrap()
        });
    }

    #[test]
    fn v3_snapshot_upgrades_and_preserves_counts_in_v4() {
        #[derive(Serialize)]
        struct LegacySnapshot {
            schema_version: u32,
            learning_enabled: bool,
            terms: Vec<serde_json::Value>,
            learned_candidates: Vec<serde_json::Value>,
        }
        let id = stable_entry_id("explicit", "", "旧版词条", "jiu ban ci tiao");
        let payload = serde_json::to_vec(&LegacySnapshot {
            schema_version: 3,
            learning_enabled: true,
            terms: vec![serde_json::json!({
                "entry_id": id,
                "text": "旧版词条",
                "pinyin": "jiu ban ci tiao",
                "origin": "explicit",
                "source_id": null,
                "selection_count": 4,
                "last_used_bucket": 12,
                "manual_adjustment": 0
            })],
            learned_candidates: vec![],
        })
        .unwrap();
        let mut raw = Vec::new();
        raw.extend_from_slice(MAGIC);
        raw.extend_from_slice(&3_u32.to_le_bytes());
        raw.extend_from_slice(&crc32(&payload).to_le_bytes());
        raw.extend_from_slice(&payload);

        let mut decoded = UserData::decode_snapshot(&raw).unwrap();
        decoded.set_node_id(derive_node_id(b"upgraded-device"));
        assert_eq!(decoded.query("jiu ban ci tiao", 4, false).unwrap()[0].entry.selection_count, 4);
    }

    #[test]
    fn crdt_contextual_delete_readd_revoke_clear_all_and_chunk_validation() {
        // 1. Contextual weight commutativity & associativity (including negative weights)
        let mut a = UserData::default();
        a.set_node_id(derive_node_id(b"node-alpha"));
        let mut b = UserData::default();
        b.set_node_id(derive_node_id(b"node-beta"));
        let mut c = UserData::default();
        c.set_node_id(derive_node_id(b"node-gamma"));

        a.record_contextual_correction(10, "这里有不同的", "mao", "猫", "冒", false);
        b.record_contextual_correction(10, "这里有不同的", "mao", "冒", "猫", false);
        b.record_contextual_correction(10, "这里有不同的", "mao", "冒", "猫", false);
        c.record_contextual_correction(10, "这里有不同的", "mao", "猫", "冒", false);

        let mut ab_c = a.clone();
        ab_c.merge_crdt(&b);
        ab_c.merge_crdt(&c);
        let mut c_ba = c.clone();
        c_ba.merge_crdt(&b);
        c_ba.merge_crdt(&a);
        assert_eq!(
            ab_c.contextual_candidate_boost(10, "这里有不同的", "mao", "猫", false),
            c_ba.contextual_candidate_boost(10, "这里有不同的", "mao", "猫", false)
        );
        assert_eq!(
            ab_c.contextual_candidate_boost(10, "这里有不同的", "mao", "冒", false),
            c_ba.contextual_candidate_boost(10, "这里有不同的", "mao", "冒", false)
        );

        // 2. Delete + re-add Explicit term survives sync against peer with older tombstone
        let mut p1 = UserData::default();
        p1.set_node_id(derive_node_id(b"p1"));
        let mut p2 = UserData::default();
        p2.set_node_id(derive_node_id(b"p2"));
        let id = p1.add_explicit(TermInput::new("复生词", "fu sheng ci")).unwrap();
        p2.merge_crdt(&p1);
        assert!(p1.remove_term(id));
        p2.merge_crdt(&p1);
        assert!(p2.query("fu sheng ci", 4, false).unwrap().is_empty());
        p1.add_explicit(TermInput::new("复生词", "fu sheng ci")).unwrap();
        p2.merge_crdt(&p1);
        p1.merge_crdt(&p2);
        assert_eq!(p1.query("fu sheng ci", 4, false).unwrap().len(), 1);
        assert_eq!(p2.query("fu sheng ci", 4, false).unwrap().len(), 1);

        // 3. revoke_source prevents resurrection from stale peer
        p1.replace_import_source(
            "dict/team",
            vec![TermInput::new("团队词", "tuan dui ci")],
        )
        .unwrap();
        p2.merge_crdt(&p1);
        assert_eq!(p1.revoke_source("dict/team"), 1);
        p1.merge_crdt(&p2);
        p2.merge_crdt(&p1);
        assert!(p1.query("tuan dui ci", 4, false).unwrap().is_empty());
        assert!(p2.query("tuan dui ci", 4, false).unwrap().is_empty());

        // 4. clear_all uses clear_all_epoch and wipes >4096 explicit/imported terms cleanly
        p1.clear_all();
        p1.merge_crdt(&p2);
        assert!(p1.query("fu sheng ci", 4, false).unwrap().is_empty());
        p2.merge_crdt(&p1);
        assert!(p2.query("fu sheng ci", 4, false).unwrap().is_empty());

        // 5. prune_terms_to preserves Explicit over Learned even when Explicit has bucket=0
        let mut pr = UserData::default();
        pr.add_explicit(TermInput::new("保留词", "bao liu ci")).unwrap();
        pr.record_composed_term(100, "学习甲", "xue xi jia", false);
        pr.record_composed_term(101, "学习乙", "xue xi yi", false);
        pr.prune_terms_to(1);
        assert_eq!(pr.query("bao liu ci", 4, false).unwrap().len(), 1);

        // 6. apply_sync_chunks rejects missing chunks from multi-chunk export
        let mut big = UserData::default();
        big.set_node_id(derive_node_id(b"big"));
        for i in 0..300_u32 {
            let py = format!("ci a{} b{}", i / 20, i % 20);
            let _ = big.record_candidate_selection(u64::from(i + 1), 10, false);
            let _ = py;
        }
        let chunks = big.export_sync_chunks(0, 16 * 1024).unwrap();
        assert!(chunks.len() >= 2, "expected multiple chunks for validation test");
        let mut recv = UserData::default();
        assert!(recv.apply_sync_chunks(&chunks[..chunks.len() - 1]).is_err());
        assert!(recv.apply_sync_chunks(&chunks).unwrap());
    }

    #[test]
    fn next_word_pairs_crdt_merge_clear_epoch_and_snapshot_roundtrip() {
        let mut phone = UserData::default();
        phone.set_node_id(derive_node_id(b"phone-nw"));
        let mut pc = UserData::default();
        pc.set_node_id(derive_node_id(b"pc-nw"));

        // Private / invalid inputs must be ignored.
        assert_eq!(
            phone.record_next_word_pair("码农", "输入法", 100, true),
            LearningOutcome::SuppressedPrivate
        );
        assert_eq!(
            phone.record_next_word_pair("code", "输入法", 100, false),
            LearningOutcome::UnknownEntry
        );
        assert_eq!(phone.next_word_pair_count(), 0);

        for _ in 0..3 {
            assert_eq!(
                phone.record_next_word_pair("码农", "输入法", 100, false),
                LearningOutcome::Updated
            );
        }
        for _ in 0..2 {
            assert_eq!(
                pc.record_next_word_pair("码农", "输入法", 102, false),
                LearningOutcome::Updated
            );
        }
        assert_eq!(
            pc.record_next_word_pair("码农", "键盘", 102, false),
            LearningOutcome::Updated
        );

        // Commutative & idempotent CRDT convergence via sync chunks.
        let phone_chunks = phone.export_sync_chunks(0, 64 * 1024).unwrap();
        let pc_chunks = pc.export_sync_chunks(0, 64 * 1024).unwrap();
        assert!(pc.apply_sync_chunks(&phone_chunks).unwrap());
        assert!(phone.apply_sync_chunks(&pc_chunks).unwrap());
        assert!(!phone.apply_sync_chunks(&pc_chunks).unwrap(), "idempotent");

        let preds_phone = phone.predict_next_word_pairs("码农", 102, 5);
        let preds_pc = pc.predict_next_word_pairs("码农", 102, 5);
        assert_eq!(preds_phone, preds_pc);
        assert_eq!(preds_phone[0].0, "输入法");
        assert_eq!(preds_phone[1].0, "键盘");
        // Sum of counts is 3 + 2 = 5 (G-Counter sum, not max!).
        let expected_boost = (0.9_f32 * (1.0_f32 + 5.0_f32).ln()).min(NEXT_WORD_MAX_BOOST);
        assert!((preds_phone[0].1 - expected_boost).abs() < 1e-4);

        // 30-day decay halves the effective count.
        let decayed_boost = phone.next_word_pair_boost("码农", "输入法", 132);
        let expected_decayed = (0.9_f32 * (1.0_f32 + 2.5_f32).ln()).min(NEXT_WORD_MAX_BOOST);
        assert!((decayed_boost - expected_decayed).abs() < 1e-4);

        // Snapshot encode/decode preserves next_word_pairs and derived index.
        let bytes = phone.encode_snapshot().unwrap();
        let decoded = UserData::decode_snapshot(&bytes).unwrap();
        assert_eq!(decoded.predict_next_word_pairs("码农", 102, 5), preds_phone);

        // clear_learned bumps clear_epoch and wipes next_word_pairs on sync.
        phone.clear_learned();
        assert_eq!(phone.next_word_pair_count(), 0);
        let wipe_chunks = phone.export_sync_chunks(0, 64 * 1024).unwrap();
        assert!(pc.apply_sync_chunks(&wipe_chunks).unwrap());
        assert_eq!(pc.next_word_pair_count(), 0);
    }

    #[test]
    fn deleted_learned_term_does_not_resurrect_after_one_observation() {
        let mut user = UserData::default();
        let pinyin = "ce shi ci";
        let text = "测试词";
        for (i, ctx) in ["语境甲", "语境乙", "语境丙"].into_iter().enumerate() {
            user.record_new_term_evidence(100 + i as u32, ctx, text, pinyin, true, false);
        }
        let id = stable_entry_id("learned", "", text, pinyin);
        assert!(user.terms.contains_key(&id), "term should promote after 3 contexts");
        assert!(user.remove_term_at(id, 105));
        assert!(!user.terms.contains_key(&id));

        // One subsequent observation must NOT immediately resurrect the deleted term.
        user.record_new_term_evidence(106, "语境丁", text, pinyin, true, false);
        assert!(!user.terms.contains_key(&id));
    }

    #[test]
    fn subword_choice_namespace_isolation_decay_clear_and_safe001() {
        let mut data = UserData::default();
        let sub_id = 0x1234_5678_9abc_def0_u64;

        // SAFE-001: private context suppresses write and reads 0.0.
        assert_eq!(
            data.record_subword_choice(sub_id, 100, true),
            LearningOutcome::SuppressedPrivate
        );
        assert_eq!(data.subword_choice_count(sub_id, 100, false), 0.0);

        // Disabled learning suppresses write.
        data.set_learning_enabled(false);
        assert_eq!(
            data.record_subword_choice(sub_id, 100, false),
            LearningOutcome::SuppressedDisabled
        );
        data.set_learning_enabled(true);

        // Normal writes increment ONLY the isolated `CNIME|subword-choice|v1|` namespace
        // and never pollute `CNIME|choice|v1|` (with or without context).
        assert_eq!(
            data.record_subword_choice(sub_id, 100, false),
            LearningOutcome::Updated
        );
        assert_eq!(
            data.record_subword_choice(sub_id, 100, false),
            LearningOutcome::Updated
        );
        assert!((data.subword_choice_count(sub_id, 100, false) - 2.0).abs() < 1e-4);
        assert_eq!(data.subword_choice_count(sub_id, 100, true), 0.0);
        assert_eq!(data.candidate_choice_count(sub_id, false, 100, false), 0.0);
        assert_eq!(data.candidate_choice_count(sub_id, true, 100, false), 0.0);

        // Snapshot encode/decode keeps VERSION = 4 and round-trips subword counts.
        let encoded = data.encode_snapshot().unwrap();
        let decoded = UserData::decode_snapshot(&encoded).unwrap();
        assert!((decoded.subword_choice_count(sub_id, 100, false) - 2.0).abs() < 1e-4);

        // 90-day exponential half-life decay: +90 -> 1.0, +270 -> 0.25.
        let at_90 = decoded.subword_choice_count(sub_id, 190, false);
        let at_270 = decoded.subword_choice_count(sub_id, 370, false);
        assert!((at_90 - 1.0).abs() < 1e-3, "expected ~1.0 at +90d, got {at_90}");
        assert!((at_270 - 0.25).abs() < 1e-3, "expected ~0.25 at +270d, got {at_270}");

        // clear_learned() wipes subword choices with zero residue.
        data.clear_learned();
        assert_eq!(data.subword_choice_count(sub_id, 100, false), 0.0);
    }

    #[test]
    fn subword_choice_crdt_merge_is_commutative_and_idempotent() {
        let mut node_a = UserData::default();
        let mut node_b = UserData::default();
        node_a.set_node_id(derive_node_id(b"subword-node-a"));
        node_b.set_node_id(derive_node_id(b"subword-node-b"));
        let id_shared = 0xaaaa_1111_u64;
        let id_only_a = 0xbbbb_2222_u64;
        let id_only_b = 0xcccc_3333_u64;

        for _ in 0..3 {
            assert_eq!(
                node_a.record_subword_choice(id_shared, 200, false),
                LearningOutcome::Updated
            );
        }
        assert_eq!(
            node_a.record_subword_choice(id_only_a, 200, false),
            LearningOutcome::Updated
        );
        for _ in 0..2 {
            assert_eq!(
                node_b.record_subword_choice(id_shared, 200, false),
                LearningOutcome::Updated
            );
        }
        assert_eq!(
            node_b.record_subword_choice(id_only_b, 200, false),
            LearningOutcome::Updated
        );

        let chunks_a = node_a.export_sync_chunks(0, 64 * 1024).unwrap();
        let chunks_b = node_b.export_sync_chunks(0, 64 * 1024).unwrap();

        assert!(node_a.apply_sync_chunks(&chunks_b).unwrap());
        assert!(node_b.apply_sync_chunks(&chunks_a).unwrap());
        // Idempotency: re-applying yields false and identical counts.
        assert!(!node_a.apply_sync_chunks(&chunks_b).unwrap());
        assert!(!node_b.apply_sync_chunks(&chunks_a).unwrap());

        for (id, expected) in [(id_shared, 5.0_f32), (id_only_a, 1.0), (id_only_b, 1.0)] {
            let ca = node_a.subword_choice_count(id, 200, false);
            let cb = node_b.subword_choice_count(id, 200, false);
            assert!(
                (ca - expected).abs() < 1e-4 && (cb - expected).abs() < 1e-4,
                "CRDT mismatch for id={id:#x}: a={ca}, b={cb}, expected={expected}"
            );
        }
    }

    #[test]
    fn t9_direct_digits_and_jianpin_indices_track_learned_manual_locked_boundaries_and_sync() {
        let mut pc = UserData::default();
        pc.set_node_id(derive_node_id(b"pc-t9-sync"));
        assert_eq!(
            pc.record_composed_term(100, "安全调试", "an quan tiao shi", false),
            LearningOutcome::Updated
        );
        pc.add_explicit(TermInput::new("西安", "xi an")).unwrap();
        pc.add_explicit(TermInput::new("先", "xian")).unwrap();

        // Direct full-digit T9 lookup (2678268426744) and locked-syllable lookup.
        let full_hits = pc.query_t9_digits("2678268426744", &[], 8, false).unwrap();
        assert_eq!(full_hits.len(), 1);
        assert_eq!(full_hits[0].entry.text, "安全调试");
        let locked_hits = pc
            .query_t9_digits("78268426744", &["an".to_owned()], 8, false)
            .unwrap();
        assert_eq!(locked_hits.len(), 1);
        assert_eq!(locked_hits[0].entry.text, "安全调试");
        assert!(
            pc.query_t9_digits("78268426744", &["bo".to_owned()], 8, false)
                .unwrap()
                .is_empty()
        );

        // Jianpin direct T9 lookup (2787 -> an quan tiao shi), including locked leading syllables
        // AND locked T9 sidebar single/digraph initials (`a`, `q`, `zh`) consistent with lexicon.
        pc.add_explicit(TermInput::new("直接", "zhi jie")).unwrap();
        pc.add_explicit(TermInput::new("字节", "zi jie")).unwrap();
        pc.add_explicit(TermInput::new("昂全调试", "ang quan tiao shi"))
            .unwrap();
        let jp_hits = pc.query_t9_jianpin("2787", &[], 8, false).unwrap();
        assert!(jp_hits.iter().any(|h| h.entry.text == "安全调试"));
        let locked_jp_hits = pc
            .query_t9_jianpin("787", &["an".to_owned()], 8, false)
            .unwrap();
        assert_eq!(locked_jp_hits.len(), 1);
        assert_eq!(locked_jp_hits[0].entry.text, "安全调试");
        assert!(
            pc.query_t9_jianpin("787", &["bo".to_owned()], 8, false)
                .unwrap()
                .is_empty()
        );
        // Single-letter sidebar initial `["a"]` matches `an`/`ang` and excludes `["b"]`.
        let init_a_hits = pc
            .query_t9_jianpin("787", &["a".to_owned()], 8, false)
            .unwrap();
        assert!(init_a_hits.iter().any(|h| h.entry.text == "安全调试"));
        assert!(
            pc.query_t9_jianpin("787", &["b".to_owned()], 8, false)
                .unwrap()
                .is_empty()
        );
        // Mixed locked full syllable + single initial `["an", "q"]` matches `an quan tiao shi`.
        let mixed_init_hits = pc
            .query_t9_jianpin("87", &["an".to_owned(), "q".to_owned()], 8, false)
            .unwrap();
        assert_eq!(mixed_init_hits.len(), 1);
        assert_eq!(mixed_init_hits[0].entry.text, "安全调试");
        assert!(
            pc.query_t9_jianpin("87", &["an".to_owned(), "p".to_owned()], 8, false)
                .unwrap()
                .is_empty()
        );
        // Digraph sidebar initial `["zh"]` matches `zhi jie` (直接) and excludes `zi jie` (字节).
        let digraph_hits = pc
            .query_t9_jianpin("5", &["zh".to_owned()], 8, false)
            .unwrap();
        assert_eq!(digraph_hits.len(), 1);
        assert_eq!(digraph_hits[0].entry.text, "直接");
        assert!(
            pc.query_t9_jianpin("", &["an".to_owned(), "quan".to_owned()], 8, false)
                .unwrap()
                .is_empty()
        );

        // Forced separator 94'26 matches "xi an" (西安) and excludes "xian" (先).
        let sep_hits = pc.query_t9_digits("94'26", &[], 8, false).unwrap();
        assert_eq!(sep_hits.len(), 1);
        assert_eq!(sep_hits[0].entry.text, "西安");
        let cont_hits = pc.query_t9_digits("9426", &[], 8, false).unwrap();
        assert_eq!(cont_hits.len(), 2);

        // Snapshot never serializes derived T9 indices and preserves equality.
        let bytes = pc.encode_snapshot().unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("t9_digits_index"));
        assert!(!text.contains("t9_jianpin_index"));
        let decoded = UserData::decode_snapshot(&bytes).unwrap();
        assert_eq!(decoded, pc);
        assert_eq!(
            decoded
                .query_t9_digits("2678268426744", &[], 8, false)
                .unwrap()[0]
                .entry
                .text,
            "安全调试"
        );

        // CRDT sync from PC to phone immediately populates phone's T9 indices.
        let mut phone = UserData::default();
        phone.set_node_id(derive_node_id(b"phone-t9-sync"));
        let chunks = pc.export_sync_chunks(0, 64 * 1024).unwrap();
        assert!(phone.apply_sync_chunks(&chunks).unwrap());
        assert_eq!(
            phone
                .query_t9_digits("2678268426744", &[], 8, false)
                .unwrap()[0]
                .entry
                .text,
            "安全调试"
        );
        assert_eq!(
            phone.query_t9_jianpin("2787", &[], 8, false).unwrap()[0]
                .entry
                .text,
            "安全调试"
        );

        // Manual snapshot excludes learned terms (SAFE-001 / learning disabled) while keeping explicit.
        let manual = phone.manual_dictionary_snapshot();
        assert!(
            manual
                .query_t9_digits("2678268426744", &[], 8, false)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            manual.query_t9_digits("94'26", &[], 8, false).unwrap()[0]
                .entry
                .text,
            "西安"
        );

        // CRDT clear_all_epoch wipes derived T9 indices completely.
        let mut wiped_remote = pc.clone();
        wiped_remote.clear_all();
        assert!(phone.merge_crdt(&wiped_remote));
        assert!(
            phone
                .query_t9_digits("26989445426", &[], 8, false)
                .unwrap()
                .is_empty()
        );
        assert!(phone.query_t9_jianpin("2995", &[], 8, false).unwrap().is_empty());
    }
}
