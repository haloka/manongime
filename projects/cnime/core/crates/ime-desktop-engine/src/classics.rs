//! Non-locking Classical Poetry, Literature & Public-Domain Story supplement layer (`CNIMECL1`).
//!
//! Isolated from `system.lexicon`, `lattice-lm.bin`, and `primary-neural.onnx`.
//! Uses single-sided modern-top1 weakness gating for 5+ character classical verses (so rare
//! classical characters are never penalized by the modern language model) and strict
//! non-locking insertion for 2–4 character entities/allusions.

use crate::primary_personalization::Promotion;
use crate::product_candidates::ProductDecodeCandidate;
use ime_ipc_protocol::{
    DecodeCandidatePayload, DecodeResolutionKind, MAX_DECODE_CANDIDATE_CHARS,
    MAX_DECODE_CANDIDATE_UTF8_BYTES, MAX_DECODE_CANDIDATES,
};
use ime_lexicon::{
    Candidate, CandidateResolutionKind, CandidateScoreKind, DecodedLexicalCoverage,
    LexiconLayerRole, stable_candidate_id,
};
use std::collections::HashSet;
use std::error::Error;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// `CNIME_TEST_CLASSICS_OFF=1` on an isolated test endpoint: disables the classics layer.
pub static CLASSICS_OFF: AtomicBool = AtomicBool::new(false);

const MAGIC: &[u8; 8] = b"CNIMECL1";
const VERSION_V1: u32 = 1;
const VERSION_V2: u32 = 2;
const HEADER_LEN: usize = 64;
const ENTRY_RECORD_LEN: usize = 16;
const SOURCE_RECORD_LEN: usize = 6;
const PINYIN_KEY_RECORD_LEN: usize = 12;
const PINYIN_REF_LEN: usize = 4;
const CONT_KEY_RECORD_LEN: usize = 20;
const CONT_TARGET_LEN: usize = 8;
const NO_SOURCE: u16 = 0xFFFF;

const CLASSICS_VERSE_WEAK_TOP1_LP_PER_CHAR: f64 = -3.6;
const CLASSICS_ENTITY_WEAK_TOP1_LP_PER_CHAR: f64 = -4.1;
const MAX_PER_KEY_CANDIDATES: usize = 2;
const MAX_ABBR_PER_KEY_CANDIDATES: usize = 3;

static INDEX: OnceLock<ClassicsIndex> = OnceLock::new();

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ClassicsKind {
    Verse = 0,
    Prose = 1,
    Entity = 2,
    Allusion = 3,
}

impl ClassicsKind {
    fn from_bits(bits: u16) -> Self {
        match bits & 0x7 {
            0 => Self::Verse,
            1 => Self::Prose,
            2 => Self::Entity,
            _ => Self::Allusion,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClassicsEntry<'a> {
    pub entry_id: u32,
    pub term: &'a str,
    pub pinyin: &'a str,
    pub source: Option<&'a str>,
    pub tier: u8,
    pub kind: ClassicsKind,
    pub popularity: u8,
    pub is_colloquial_alt: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClassicsContinuation {
    pub stable_id: u64,
    pub text: String,
    pub subtitle: Option<String>,
    pub weight: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApplyOutcome {
    None,
    AnnotatedExisting,
    Inserted,
    Promoted,
}

#[derive(Clone, Copy)]
struct EntryRecord {
    text_off: usize,
    text_len: usize,
    pinyin_off: usize,
    pinyin_len: usize,
    source_id: u16,
    meta: u16,
}

#[derive(Clone, Copy)]
struct SourceRecord {
    off: usize,
    len: usize,
}

#[derive(Clone, Copy)]
struct PinyinKeyRecord {
    off: usize,
    len: usize,
    first: usize,
    count: usize,
}

#[derive(Clone, Copy)]
struct ContKeyRecord {
    prev_hash: u64,
    prev_off: usize,
    prev_len: usize,
    count: usize,
    first: usize,
}

#[derive(Clone, Copy)]
struct ContTargetRecord {
    next_entry_id: u32,
    weight: u16,
}

pub struct ClassicsIndex {
    bytes: Vec<u8>,
    entry_count: usize,
    source_count: usize,
    pinyin_key_count: usize,
    cont_key_count: usize,
    abbr_key_count: usize,
    slash_key_count: usize,
    entry_off: usize,
    source_off: usize,
    pkey_off: usize,
    pref_off: usize,
    ckey_off: usize,
    ctgt_off: usize,
    akey_off: usize,
    aref_off: usize,
    skey_off: usize,
    sref_off: usize,
    blob_off: usize,
    stable_ids: HashSet<u64>,
}

fn read_u16_le(bytes: &[u8], off: usize) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

fn read_u64_le(bytes: &[u8], off: usize) -> Option<u64> {
    let slice: [u8; 8] = bytes.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(slice))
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

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325_u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01B3);
    }
    hash
}

pub fn classics_stable_id(term: &str, pinyin: &str) -> u64 {
    stable_candidate_id(&format!("cnime-classics-v1|{term}"), pinyin)
}

impl ClassicsIndex {
    pub fn from_bytes(bytes: Vec<u8>) -> Option<Self> {
        if bytes.len() < HEADER_LEN || bytes.get(..8)? != MAGIC {
            return None;
        }
        let version = read_u32_le(&bytes, 8)?;
        let stored_crc = read_u32_le(&bytes, 12)?;
        let entry_count = usize::try_from(read_u32_le(&bytes, 16)?).ok()?;
        let source_count = usize::try_from(read_u32_le(&bytes, 20)?).ok()?;
        let trad_override_count = read_u32_le(&bytes, 24)?;
        let pinyin_key_count = usize::try_from(read_u32_le(&bytes, 28)?).ok()?;
        let pinyin_ref_count = usize::try_from(read_u32_le(&bytes, 32)?).ok()?;
        let cont_key_count = usize::try_from(read_u32_le(&bytes, 36)?).ok()?;
        let cont_target_count = usize::try_from(read_u32_le(&bytes, 40)?).ok()?;
        if (version != VERSION_V1 && version != VERSION_V2) || trad_override_count != 0 {
            return None;
        }
        let (abbr_key_count, abbr_ref_count, slash_key_count, slash_ref_count) =
            if version == VERSION_V1 {
                if bytes.get(44..HEADER_LEN)?.iter().any(|&b| b != 0) {
                    return None;
                }
                (0, 0, 0, 0)
            } else {
                let ak = usize::try_from(read_u32_le(&bytes, 44)?).ok()?;
                let ar = usize::try_from(read_u32_le(&bytes, 48)?).ok()?;
                let sk = usize::try_from(read_u32_le(&bytes, 52)?).ok()?;
                let sr = usize::try_from(read_u32_le(&bytes, 56)?).ok()?;
                if read_u32_le(&bytes, 60)? != 0 {
                    return None;
                }
                (ak, ar, sk, sr)
            };
        if crc32_ieee(&bytes[HEADER_LEN..]) != stored_crc {
            return None;
        }

        let entry_off = HEADER_LEN;
        let source_off = entry_off.checked_add(entry_count.checked_mul(ENTRY_RECORD_LEN)?)?;
        let pkey_off = source_off.checked_add(source_count.checked_mul(SOURCE_RECORD_LEN)?)?;
        let pref_off = pkey_off.checked_add(pinyin_key_count.checked_mul(PINYIN_KEY_RECORD_LEN)?)?;
        let ckey_off = pref_off.checked_add(pinyin_ref_count.checked_mul(PINYIN_REF_LEN)?)?;
        let ctgt_off = ckey_off.checked_add(cont_key_count.checked_mul(CONT_KEY_RECORD_LEN)?)?;
        let akey_off = ctgt_off.checked_add(cont_target_count.checked_mul(CONT_TARGET_LEN)?)?;
        let aref_off = akey_off.checked_add(abbr_key_count.checked_mul(PINYIN_KEY_RECORD_LEN)?)?;
        let skey_off = aref_off.checked_add(abbr_ref_count.checked_mul(PINYIN_REF_LEN)?)?;
        let sref_off = skey_off.checked_add(slash_key_count.checked_mul(PINYIN_KEY_RECORD_LEN)?)?;
        let blob_off = sref_off.checked_add(slash_ref_count.checked_mul(PINYIN_REF_LEN)?)?;
        if blob_off > bytes.len() {
            return None;
        }
        let blob = &bytes[blob_off..];

        let mut stable_ids = HashSet::with_capacity(entry_count);
        for idx in 0..entry_count {
            let rec = Self::read_entry_record(&bytes, entry_off, idx)?;
            let text_bytes = blob.get(rec.text_off..rec.text_off.checked_add(rec.text_len)?)?;
            let py_bytes = blob.get(rec.pinyin_off..rec.pinyin_off.checked_add(rec.pinyin_len)?)?;
            let term = std::str::from_utf8(text_bytes).ok()?;
            let py = std::str::from_utf8(py_bytes).ok()?;
            if term.is_empty() || py.is_empty() {
                return None;
            }
            if rec.source_id != NO_SOURCE && usize::from(rec.source_id) >= source_count {
                return None;
            }
            stable_ids.insert(classics_stable_id(term, py));
        }

        for idx in 0..source_count {
            let rec = Self::read_source_record(&bytes, source_off, idx)?;
            let s_bytes = blob.get(rec.off..rec.off.checked_add(rec.len)?)?;
            std::str::from_utf8(s_bytes).ok()?;
        }

        let mut prev_key: Option<&str> = None;
        for idx in 0..pinyin_key_count {
            let rec = Self::read_pkey_record(&bytes, pkey_off, idx)?;
            if rec.count == 0 || rec.first.checked_add(rec.count)? > pinyin_ref_count {
                return None;
            }
            let key_bytes = blob.get(rec.off..rec.off.checked_add(rec.len)?)?;
            let key = std::str::from_utf8(key_bytes).ok()?;
            if prev_key.is_some_and(|prev| prev >= key) {
                return None;
            }
            prev_key = Some(key);
            for ref_idx in rec.first..rec.first + rec.count {
                let raw_ref = read_u32_le(&bytes, pref_off + ref_idx * PINYIN_REF_LEN)?;
                let eid = usize::try_from(raw_ref & 0x7FFF_FFFF).ok()?;
                if eid >= entry_count {
                    return None;
                }
            }
        }

        let mut prev_ckey: Option<(u64, &str)> = None;
        for idx in 0..cont_key_count {
            let rec = Self::read_ckey_record(&bytes, ckey_off, idx)?;
            if rec.count == 0 || rec.first.checked_add(rec.count)? > cont_target_count {
                return None;
            }
            let p_bytes = blob.get(rec.prev_off..rec.prev_off.checked_add(rec.prev_len)?)?;
            let prev_str = std::str::from_utf8(p_bytes).ok()?;
            if fnv1a64(p_bytes) != rec.prev_hash {
                return None;
            }
            if prev_ckey.is_some_and(|prev| prev >= (rec.prev_hash, prev_str)) {
                return None;
            }
            prev_ckey = Some((rec.prev_hash, prev_str));
            for t_idx in rec.first..rec.first + rec.count {
                let tgt = Self::read_ctarget_record(&bytes, ctgt_off, t_idx)?;
                if usize::try_from(tgt.next_entry_id).ok()? >= entry_count {
                    return None;
                }
            }
        }

        let mut prev_akey: Option<&str> = None;
        for idx in 0..abbr_key_count {
            let rec = Self::read_pkey_record(&bytes, akey_off, idx)?;
            if rec.count == 0 || rec.first.checked_add(rec.count)? > abbr_ref_count {
                return None;
            }
            let key_bytes = blob.get(rec.off..rec.off.checked_add(rec.len)?)?;
            let key = std::str::from_utf8(key_bytes).ok()?;
            if key.is_empty() || prev_akey.is_some_and(|prev| prev >= key) {
                return None;
            }
            prev_akey = Some(key);
            for ref_idx in rec.first..rec.first + rec.count {
                let raw_ref = read_u32_le(&bytes, aref_off + ref_idx * PINYIN_REF_LEN)?;
                let eid = usize::try_from(raw_ref & 0x7FFF_FFFF).ok()?;
                if eid >= entry_count {
                    return None;
                }
            }
        }

        let mut prev_skey: Option<&str> = None;
        for idx in 0..slash_key_count {
            let rec = Self::read_pkey_record(&bytes, skey_off, idx)?;
            if rec.count == 0 || rec.first.checked_add(rec.count)? > slash_ref_count {
                return None;
            }
            let key_bytes = blob.get(rec.off..rec.off.checked_add(rec.len)?)?;
            let key = std::str::from_utf8(key_bytes).ok()?;
            if prev_skey.is_some_and(|prev| prev >= key) {
                return None;
            }
            prev_skey = Some(key);
            for ref_idx in rec.first..rec.first + rec.count {
                let eid = usize::try_from(read_u32_le(&bytes, sref_off + ref_idx * PINYIN_REF_LEN)?).ok()?;
                if eid >= entry_count {
                    return None;
                }
            }
        }

        Some(Self {
            bytes,
            entry_count,
            source_count,
            pinyin_key_count,
            cont_key_count,
            abbr_key_count,
            slash_key_count,
            entry_off,
            source_off,
            pkey_off,
            pref_off,
            ckey_off,
            ctgt_off,
            akey_off,
            aref_off,
            skey_off,
            sref_off,
            blob_off,
            stable_ids,
        })
    }

    pub fn load_from_path(path: &Path) -> Result<Self, Box<dyn Error>> {
        let bytes = std::fs::read(path)
            .map_err(|error| format!("failed to read classics layer {}: {error}", path.display()))?;
        Self::from_bytes(bytes)
            .ok_or_else(|| format!("invalid classics layer {}", path.display()).into())
    }

    #[must_use]
    pub fn entry_count(&self) -> usize {
        self.entry_count
    }

    #[must_use]
    pub fn contains_stable_id(&self, stable_id: u64) -> bool {
        self.stable_ids.contains(&stable_id)
    }

    #[must_use]
    pub fn contains_clause(&self, clause: &str) -> bool {
        let normalized = strip_clause_punctuation(clause);
        !normalized.is_empty() && self.find_cont_key(normalized).is_some()
    }

    fn read_entry_record(bytes: &[u8], entry_off: usize, idx: usize) -> Option<EntryRecord> {
        let base = entry_off.checked_add(idx.checked_mul(ENTRY_RECORD_LEN)?)?;
        Some(EntryRecord {
            text_off: usize::try_from(read_u32_le(bytes, base)?).ok()?,
            text_len: usize::from(read_u16_le(bytes, base + 4)?),
            pinyin_off: usize::try_from(read_u32_le(bytes, base + 6)?).ok()?,
            pinyin_len: usize::from(read_u16_le(bytes, base + 10)?),
            source_id: read_u16_le(bytes, base + 12)?,
            meta: read_u16_le(bytes, base + 14)?,
        })
    }

    fn read_source_record(bytes: &[u8], source_off: usize, idx: usize) -> Option<SourceRecord> {
        let base = source_off.checked_add(idx.checked_mul(SOURCE_RECORD_LEN)?)?;
        Some(SourceRecord {
            off: usize::try_from(read_u32_le(bytes, base)?).ok()?,
            len: usize::from(read_u16_le(bytes, base + 4)?),
        })
    }

    fn read_pkey_record(bytes: &[u8], pkey_off: usize, idx: usize) -> Option<PinyinKeyRecord> {
        let base = pkey_off.checked_add(idx.checked_mul(PINYIN_KEY_RECORD_LEN)?)?;
        Some(PinyinKeyRecord {
            off: usize::try_from(read_u32_le(bytes, base)?).ok()?,
            len: usize::from(read_u16_le(bytes, base + 4)?),
            first: usize::try_from(read_u32_le(bytes, base + 6)?).ok()?,
            count: usize::from(read_u16_le(bytes, base + 10)?),
        })
    }

    fn read_ckey_record(bytes: &[u8], ckey_off: usize, idx: usize) -> Option<ContKeyRecord> {
        let base = ckey_off.checked_add(idx.checked_mul(CONT_KEY_RECORD_LEN)?)?;
        Some(ContKeyRecord {
            prev_hash: read_u64_le(bytes, base)?,
            prev_off: usize::try_from(read_u32_le(bytes, base + 8)?).ok()?,
            prev_len: usize::from(read_u16_le(bytes, base + 12)?),
            count: usize::from(read_u16_le(bytes, base + 14)?),
            first: usize::try_from(read_u32_le(bytes, base + 16)?).ok()?,
        })
    }

    fn read_ctarget_record(bytes: &[u8], ctgt_off: usize, idx: usize) -> Option<ContTargetRecord> {
        let base = ctgt_off.checked_add(idx.checked_mul(CONT_TARGET_LEN)?)?;
        Some(ContTargetRecord {
            next_entry_id: read_u32_le(bytes, base)?,
            weight: read_u16_le(bytes, base + 4)?,
        })
    }

    fn blob_str(blob: &[u8], off: usize, len: usize) -> Option<&str> {
        let end = off.checked_add(len)?;
        std::str::from_utf8(blob.get(off..end)?).ok()
    }

    fn entry(&self, entry_id: u32, is_colloquial_alt: bool) -> Option<ClassicsEntry<'_>> {
        let idx = usize::try_from(entry_id).ok()?;
        if idx >= self.entry_count {
            return None;
        }
        let rec = Self::read_entry_record(&self.bytes, self.entry_off, idx)?;
        let blob = self.bytes.get(self.blob_off..)?;
        let term = Self::blob_str(blob, rec.text_off, rec.text_len)?;
        let pinyin = Self::blob_str(blob, rec.pinyin_off, rec.pinyin_len)?;
        let source = if rec.source_id == NO_SOURCE || usize::from(rec.source_id) >= self.source_count {
            None
        } else {
            let srec = Self::read_source_record(&self.bytes, self.source_off, usize::from(rec.source_id))?;
            Self::blob_str(blob, srec.off, srec.len)
        };
        Some(ClassicsEntry {
            entry_id,
            term,
            pinyin,
            source,
            tier: ((rec.meta >> 14) & 0x3) as u8,
            kind: ClassicsKind::from_bits(rec.meta >> 11),
            popularity: (rec.meta & 0xFF) as u8,
            is_colloquial_alt,
        })
    }

    pub fn lookup(&self, compact_pinyin: &str) -> Vec<ClassicsEntry<'_>> {
        self.lookup_key_table(self.pkey_off, self.pinyin_key_count, self.pref_off, compact_pinyin)
    }

    pub fn lookup_abbr(&self, compact_abbr: &str) -> Vec<ClassicsEntry<'_>> {
        if self.abbr_key_count == 0 || compact_abbr.is_empty() {
            return Vec::new();
        }
        self.lookup_key_table(self.akey_off, self.abbr_key_count, self.aref_off, compact_abbr)
    }

    fn lookup_key_table(
        &self,
        key_off: usize,
        key_count: usize,
        ref_off: usize,
        target: &str,
    ) -> Vec<ClassicsEntry<'_>> {
        let Some(blob) = self.bytes.get(self.blob_off..) else {
            return Vec::new();
        };
        let mut lo = 0_usize;
        let mut hi = key_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let Some(rec) = Self::read_pkey_record(&self.bytes, key_off, mid) else {
                return Vec::new();
            };
            let key = Self::blob_str(blob, rec.off, rec.len).unwrap_or_default();
            match key.cmp(target) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let mut out = Vec::with_capacity(rec.count);
                    let ref_end = rec.first.saturating_add(rec.count);
                    for ref_idx in rec.first..ref_end {
                        let Some(byte_off) = ref_idx
                            .checked_mul(PINYIN_REF_LEN)
                            .and_then(|d| ref_off.checked_add(d))
                        else {
                            break;
                        };
                        let Some(raw_ref) = read_u32_le(&self.bytes, byte_off) else {
                            break;
                        };
                        let eid = raw_ref & 0x7FFF_FFFF;
                        let is_alt = (raw_ref >> 31) != 0;
                        if let Some(entry) = self.entry(eid, is_alt) {
                            out.push(entry);
                        }
                    }
                    return out;
                }
            }
        }
        Vec::new()
    }

    fn lower_bound_slash_key(&self, key_lower: &str) -> usize {
        let Some(blob) = self.bytes.get(self.blob_off..) else {
            return self.slash_key_count;
        };
        let mut lo = 0_usize;
        let mut hi = self.slash_key_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let Some(rec) = Self::read_pkey_record(&self.bytes, self.skey_off, mid) else {
                return lo;
            };
            let key = Self::blob_str(blob, rec.off, rec.len).unwrap_or_default();
            if key < key_lower {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    fn lookup_slash_single(&self, key_lower: &str, limit: usize) -> Vec<ClassicsEntry<'_>> {
        if self.slash_key_count == 0 || limit == 0 {
            return Vec::new();
        }
        let Some(blob) = self.bytes.get(self.blob_off..) else {
            return Vec::new();
        };
        let start = self.lower_bound_slash_key(key_lower);
        let mut out = Vec::with_capacity(limit.min(32));
        let mut seen = HashSet::new();
        let mut scan_from = start;

        if start < self.slash_key_count
            && let Some(rec) = Self::read_pkey_record(&self.bytes, self.skey_off, start)
        {
            let key = Self::blob_str(blob, rec.off, rec.len).unwrap_or_default();
            if key == key_lower {
                let ref_end = rec.first.saturating_add(rec.count);
                for ref_idx in rec.first..ref_end {
                    if out.len() >= limit {
                        return out;
                    }
                    let Some(byte_off) = ref_idx
                        .checked_mul(PINYIN_REF_LEN)
                        .and_then(|d| self.sref_off.checked_add(d))
                    else {
                        break;
                    };
                    let Some(eid) = read_u32_le(&self.bytes, byte_off) else {
                        break;
                    };
                    if seen.insert(eid)
                        && let Some(entry) = self.entry(eid, false)
                    {
                        out.push(entry);
                    }
                }
                scan_from = start.saturating_add(1);
            }
        }

        if key_lower.len() >= 2 && out.len() < limit && scan_from < self.slash_key_count {
            let mut prefix_hits: Vec<(usize, ClassicsEntry<'_>)> = Vec::new();
            let scan_end = self.slash_key_count.min(scan_from.saturating_add(64));
            for idx in scan_from..scan_end {
                let Some(rec) = Self::read_pkey_record(&self.bytes, self.skey_off, idx) else {
                    break;
                };
                let key = Self::blob_str(blob, rec.off, rec.len).unwrap_or_default();
                if !key.starts_with(key_lower) {
                    break;
                }
                let ref_end = rec.first.saturating_add(rec.count);
                for ref_idx in rec.first..ref_end {
                    let Some(byte_off) = ref_idx
                        .checked_mul(PINYIN_REF_LEN)
                        .and_then(|d| self.sref_off.checked_add(d))
                    else {
                        break;
                    };
                    let Some(eid) = read_u32_le(&self.bytes, byte_off) else {
                        break;
                    };
                    if seen.insert(eid)
                        && let Some(entry) = self.entry(eid, false)
                    {
                        prefix_hits.push((ref_idx - rec.first, entry));
                    }
                }
            }
            prefix_hits.sort_by_key(|(rank_in_key, e)| {
                (*rank_in_key, e.tier, std::cmp::Reverse(e.popularity), e.entry_id)
            });
            for (_, entry) in prefix_hits {
                if out.len() >= limit {
                    break;
                }
                out.push(entry);
            }
        }

        out
    }

    pub fn lookup_slash(&self, subquery: &str, limit: usize) -> Vec<ClassicsEntry<'_>> {
        if self.slash_key_count == 0 || limit == 0 {
            return Vec::new();
        }
        let norm = subquery.trim_matches(|ch| ch == '-' || ch == '_').to_ascii_lowercase();
        let parts: Vec<&str> = norm
            .split(['-', '_'])
            .filter(|part| !part.is_empty())
            .collect();
        if parts.is_empty() {
            return self.lookup_slash_single("", limit);
        }
        if parts.len() == 1 {
            return self.lookup_slash_single(parts[0], limit);
        }

        let mut candidates = self.lookup_slash_single(parts[0], 128);
        if candidates.is_empty() {
            return candidates;
        }
        for &part in &parts[1..] {
            let filter_ids: HashSet<u32> = self
                .lookup_slash_single(part, 128)
                .into_iter()
                .map(|e| e.entry_id)
                .collect();
            candidates.retain(|e| filter_ids.contains(&e.entry_id));
            if candidates.is_empty() {
                return candidates;
            }
        }
        candidates.truncate(limit);
        candidates
    }

    fn find_cont_key(&self, prev_clause: &str) -> Option<ContKeyRecord> {
        let target_hash = fnv1a64(prev_clause.as_bytes());
        let blob = self.bytes.get(self.blob_off..)?;
        let mut lo = 0_usize;
        let mut hi = self.cont_key_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let rec = Self::read_ckey_record(&self.bytes, self.ckey_off, mid)?;
            let key_str = Self::blob_str(blob, rec.prev_off, rec.prev_len)?;
            match (rec.prev_hash, key_str).cmp(&(target_hash, prev_clause)) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(rec),
            }
        }
        None
    }

    pub fn lookup_continuations(&self, prev_clause: &str, limit: usize) -> Vec<ClassicsContinuation> {
        let normalized = strip_clause_punctuation(prev_clause);
        if normalized.is_empty() || limit == 0 {
            return Vec::new();
        }
        let Some(rec) = self.find_cont_key(normalized) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(rec.count.min(limit));
        for idx in rec.first..rec.first + rec.count {
            if out.len() >= limit {
                break;
            }
            let Some(tgt) = Self::read_ctarget_record(&self.bytes, self.ctgt_off, idx) else {
                break;
            };
            if let Some(entry) = self.entry(tgt.next_entry_id, false) {
                out.push(ClassicsContinuation {
                    stable_id: classics_stable_id(entry.term, entry.pinyin),
                    text: entry.term.to_owned(),
                    subtitle: entry.source.map(str::to_owned),
                    weight: tgt.weight,
                });
            }
        }
        out
    }
}

pub fn initialize_from_path(path: &Path) -> Result<(), Box<dyn Error>> {
    let index = ClassicsIndex::load_from_path(path)?;
    if INDEX.get().is_none() {
        let _ = INDEX.set(index);
    }
    Ok(())
}

#[cfg(any(test, feature = "test-fixtures"))]
pub fn initialize_test_fixture() {
    let _ = INDEX.get_or_init(|| {
        let mut bytes = Vec::with_capacity(HEADER_LEN);
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&VERSION_V1.to_le_bytes());
        bytes.extend_from_slice(&crc32_ieee(&[]).to_le_bytes());
        bytes.extend_from_slice(&[0_u8; HEADER_LEN - 16]);
        ClassicsIndex::from_bytes(bytes).expect("valid empty test classics fixture")
    });
}

pub fn try_global_index() -> Option<&'static ClassicsIndex> {
    #[cfg(test)]
    if let Some(idx) = TEST_INDEX_OVERRIDE.with(|cell| cell.get()) {
        return Some(idx);
    }
    INDEX.get()
}

#[cfg(test)]
thread_local! {
    static TEST_INDEX_OVERRIDE: std::cell::Cell<Option<&'static ClassicsIndex>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_synthetic_test_index<R>(
    entries: &[(u8, ClassicsKind, u8, &str, &str, Option<&str>, &[&str])],
    continuations: &[(&str, &str, u16)],
    f: impl FnOnce() -> R,
) -> R {
    with_synthetic_test_index_v2(entries, continuations, &[], &[], f)
}

#[cfg(test)]
pub(crate) fn with_synthetic_test_index_v2<R>(
    entries: &[(u8, ClassicsKind, u8, &str, &str, Option<&str>, &[&str])],
    continuations: &[(&str, &str, u16)],
    abbrs: &[(&str, &[&str])],
    slashes: &[(&str, &[&str])],
    f: impl FnOnce() -> R,
) -> R {
    struct Reset(Option<&'static ClassicsIndex>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_INDEX_OVERRIDE.with(|cell| cell.set(self.0));
        }
    }
    let bytes = tests::encode_synthetic_v2(entries, continuations, abbrs, slashes);
    let idx: &'static ClassicsIndex =
        Box::leak(Box::new(ClassicsIndex::from_bytes(bytes).expect("synthetic classics v2")));
    let prev = TEST_INDEX_OVERRIDE.with(|cell| cell.replace(Some(idx)));
    let _reset = Reset(prev);
    f()
}

fn strip_clause_punctuation(s: &str) -> &str {
    s.trim().trim_matches(|ch: char| {
        matches!(
            ch,
            '，' | '。' | '；' | '！' | '？' | '、' | '：' | '“' | '”' | '‘' | '’'
                | '「' | '」' | '『' | '』' | '《' | '》' | ',' | '.' | ';' | '!' | '?' | ':'
                | '"' | '\'' | ' ' | '\t'
        )
    })
}

pub fn trailing_clause_from_context(left_context: &str) -> &str {
    let trimmed = strip_clause_punctuation(left_context);
    if trimmed.is_empty() {
        return "";
    }
    let start = trimmed
        .rfind(|ch: char| {
            matches!(
                ch,
                '，' | '。' | '；' | '！' | '？' | '、' | '：' | '“' | '「' | '『' | '\n' | '\r'
                    | ',' | '.' | ';' | '!' | '?' | ':'
            )
        })
        .map_or(0, |pos| {
            pos + trimmed[pos..].chars().next().map_or(1, char::len_utf8)
        });
    let clause = trimmed[start..].trim();
    if clause.chars().count() > 16 {
        return "";
    }
    clause
}

pub fn predict_continuations(
    index: &ClassicsIndex,
    prev2: &str,
    prev1: &str,
    left_context: &str,
    limit: usize,
) -> Vec<ClassicsContinuation> {
    if CLASSICS_OFF.load(Ordering::Relaxed) || limit == 0 {
        return Vec::new();
    }
    let p1 = strip_clause_punctuation(prev1);
    if !p1.is_empty() {
        let hits = index.lookup_continuations(p1, limit);
        if !hits.is_empty() {
            return hits;
        }
    }
    let p2 = strip_clause_punctuation(prev2);
    if p1.is_empty() && !p2.is_empty() {
        let hits = index.lookup_continuations(p2, limit);
        if !hits.is_empty() {
            return hits;
        }
    }
    let tail = trailing_clause_from_context(left_context);
    if !tail.is_empty() && tail != p1 {
        return index.lookup_continuations(tail, limit);
    }
    Vec::new()
}

fn is_literary_context(index: &ClassicsIndex, context: &str) -> bool {
    let trimmed = context.trim_end();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed
        .chars()
        .next_back()
        .is_some_and(|ch| matches!(ch, '《' | '“' | '‘' | '「' | '『' | '：' | '—'))
    {
        return true;
    }
    let tail = trailing_clause_from_context(trimmed);
    !tail.is_empty() && index.contains_clause(tail)
}

fn entry_weight(entry: &ClassicsEntry<'_>) -> f32 {
    let tier_bonus = match entry.tier {
        1 => 12.0,
        3 => 9.0,
        _ => 7.0,
    };
    tier_bonus + f32::from(entry.popularity) / 64.0
}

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

/// Applies classical poetry, prose & story supplement candidates with zero modern-word hijacking.
///
/// Returns `(outcome, injected_stable_ids)` so caller can track selection learning in
/// `recent_classics_decodes` without polluting `ObservedDecode` / `DailyUseObservation`.
#[allow(clippy::too_many_arguments)]
pub fn apply(
    index: &ClassicsIndex,
    raw_pinyin: &str,
    context: &str,
    baseline_kind: CandidateResolutionKind,
    resolution_kind: DecodeResolutionKind,
    correction_count: usize,
    decision_locked: bool,
    primary_promotion: Promotion,
    learned: impl Fn(&Candidate) -> bool,
    mut language_scorer: Option<&mut dyn FnMut(&str, &str) -> (f64, bool)>,
    product_limit: usize,
    page_size: usize,
    primary: &mut Vec<ProductDecodeCandidate>,
) -> (ApplyOutcome, Vec<u64>) {
    if CLASSICS_OFF.load(Ordering::Relaxed)
        || correction_count != 0
        || !matches!(
            resolution_kind,
            DecodeResolutionKind::Decoded | DecodeResolutionKind::Exact
        )
        || raw_pinyin.is_empty()
        || raw_pinyin.starts_with('/')
        || product_limit == 0
    {
        return (ApplyOutcome::None, Vec::new());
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
            return (ApplyOutcome::None, Vec::new());
        };

    let entries = index.lookup(compact_raw.as_ref());
    if entries.is_empty() {
        return (ApplyOutcome::None, Vec::new());
    }

    let raw_len = raw_pinyin.len();
    let first_is_complete = primary
        .first()
        .is_some_and(|first| first.consumed_input_bytes == raw_len);
    let first_is_learned = primary.first().is_some_and(|first| learned(&first.candidate));
    let literary_ctx = is_literary_context(index, context);

    // Build candidate objects (canonical or learned first, up to MAX_PER_KEY_CANDIDATES).
    let mut ranked_entries: Vec<ClassicsEntry<'_>> = entries.into_iter().collect();
    ranked_entries.sort_by_key(|e| {
        let id = classics_stable_id(e.term, e.pinyin);
        let dummy = Candidate {
            stable_id: id,
            term: e.term.to_owned(),
            pinyin: e.pinyin.to_owned(),
            weight: entry_weight(e),
            score_kind: CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::RecallOnly,
            lexical_coverage: DecodedLexicalCoverage {
                covered_syllables: 0,
                total_syllables: 0,
            },
            terms: Vec::new(),
            term_pinyin: Vec::new(),
        };
        (
            if learned(&dummy) { 0_u8 } else { 1_u8 },
            e.tier,
            if e.is_colloquial_alt { 1_u8 } else { 0_u8 },
            std::cmp::Reverse(e.popularity),
            e.entry_id,
        )
    });

    let mut outcome = ApplyOutcome::None;
    let mut injected_ids = Vec::new();
    let mut inserted_count = 0_usize;

    for entry in ranked_entries {
        if inserted_count >= MAX_PER_KEY_CANDIDATES {
            break;
        }
        let char_count = entry.term.chars().count();
        let is_long_verse =
            matches!(entry.kind, ClassicsKind::Verse | ClassicsKind::Prose) && char_count >= 5;

        // Deduplicate against existing primary rows.
        if let Some(existing) = primary.iter_mut().find(|c| c.candidate.term == entry.term) {
            if (is_long_verse || (char_count >= 4 && entry.tier != 2))
                && existing.subtitle.is_none()
                && let Some(src) = entry.source
            {
                existing.subtitle = Some(src.to_owned());
                if outcome == ApplyOutcome::None {
                    outcome = ApplyOutcome::AnnotatedExisting;
                }
            }
            continue;
        }

        let n_syl = entry.pinyin.split_ascii_whitespace().count();
        let stable_id = classics_stable_id(entry.term, entry.pinyin);
        let cand = ProductDecodeCandidate {
            candidate: Candidate {
                stable_id,
                term: entry.term.to_owned(),
                pinyin: entry.pinyin.to_owned(),
                weight: entry_weight(&entry),
                score_kind: CandidateScoreKind::LexiconFrequency,
                source_role: LexiconLayerRole::RecallOnly,
                lexical_coverage: DecodedLexicalCoverage {
                    covered_syllables: n_syl,
                    total_syllables: n_syl,
                },
                terms: vec![entry.term.to_owned()],
                term_pinyin: vec![entry.pinyin.to_owned()],
            },
            consumed_input_bytes: raw_len,
            subtitle: if is_long_verse || entry.tier != 2 {
                entry.source.map(str::to_owned)
            } else {
                None
            },
        };

        let cand_is_learned = learned(&cand.candidate);
        let no_complete_primary = !primary.iter().any(|c| c.consumed_input_bytes == raw_len);
        let can_consider_top1 = inserted_count == 0
            && outcome != ApplyOutcome::Promoted
            && !decision_locked
            && primary_promotion == Promotion::None
            && (first_is_complete || (no_complete_primary && is_long_verse && entry.tier == 1))
            && !first_is_learned;

        if can_consider_top1 {
            let promote = if is_long_verse {
                // P0-1 fix: single-sided check on modern primary[0] only — never score classical
                // verses against the modern white-prose LM (rare Han characters trigger UNK).
                cand_is_learned
                    || literary_ctx
                    || (baseline_kind == CandidateResolutionKind::Decoded
                        && (no_complete_primary
                            || primary[0].candidate.terms.len() >= 3
                            || (entry.tier == 1 && primary[0].candidate.terms.len() >= 2)
                            || language_scorer.as_deref_mut().is_some_and(|scorer| {
                                let (top0_lp, top0_unk) =
                                    scorer(context, &primary[0].candidate.term);
                                let top0_chars =
                                    primary[0].candidate.term.chars().count().max(1) as f64;
                                top0_unk
                                    || (top0_lp / top0_chars
                                        <= CLASSICS_VERSE_WEAK_TOP1_LP_PER_CHAR)
                            })))
            } else {
                // 2-4 char entities / idioms / allusions: strict non-locking protection.
                baseline_kind == CandidateResolutionKind::Decoded
                    && (cand_is_learned
                        || (char_count >= 3
                            && primary[0].candidate.terms.len() >= 2
                            && (literary_ctx
                                || language_scorer.as_deref_mut().is_some_and(|scorer| {
                                    let (top0_lp, top0_unk) =
                                        scorer(context, &primary[0].candidate.term);
                                    let (cand_lp, cand_unk) = scorer(context, entry.term);
                                    if top0_unk || cand_unk {
                                        return false;
                                    }
                                    let top0_chars =
                                        primary[0].candidate.term.chars().count().max(1) as f64;
                                    top0_lp / top0_chars
                                        <= CLASSICS_ENTITY_WEAK_TOP1_LP_PER_CHAR
                                        && cand_lp >= top0_lp - 1.5
                                }))))
            };

            if promote {
                primary.insert(0, cand);
                keep_first_page_complete_rows(primary, raw_len, 3, page_size);
                primary.truncate(product_limit);
                injected_ids.push(stable_id);
                inserted_count += 1;
                outcome = ApplyOutcome::Promoted;
                continue;
            }
        }

        // Safe non-top1 insertion (never hijack modern Exact #1 or Page-1 top rows).
        if !first_is_complete {
            continue;
        }
        let complete_count = primary
            .iter()
            .take_while(|c| c.consumed_input_bytes == raw_len)
            .count();

        let inserted = match baseline_kind {
            CandidateResolutionKind::Decoded => {
                if complete_count < 3 && complete_count < product_limit {
                    primary.insert(complete_count, cand);
                    true
                } else if is_long_verse && complete_count >= 3 && !learned(&primary[2].candidate) {
                    primary.insert(2, cand);
                    keep_first_page_complete_rows(primary, raw_len, 3, page_size);
                    true
                } else if primary.len() > page_size && page_size < product_limit {
                    primary.insert(page_size, cand);
                    true
                } else if primary.len() < product_limit {
                    primary.push(cand);
                    true
                } else {
                    false
                }
            }
            CandidateResolutionKind::Exact => {
                if is_long_verse && cand_is_learned && !first_is_learned {
                    let pos = complete_count.clamp(1, 2).min(primary.len());
                    primary.insert(pos, cand);
                    keep_first_page_complete_rows(primary, raw_len, 3, page_size);
                    true
                } else if primary.len() >= page_size && page_size < product_limit {
                    primary.insert(page_size, cand);
                    true
                } else if primary.len() < product_limit {
                    primary.push(cand);
                    true
                } else {
                    false
                }
            }
            CandidateResolutionKind::Completion => false,
        };

        if inserted {
            primary.truncate(product_limit);
            injected_ids.push(stable_id);
            inserted_count += 1;
            if outcome == ApplyOutcome::None {
                outcome = ApplyOutcome::Inserted;
            }
        }
    }

    (outcome, injected_ids)
}

pub fn parse_slash_query(raw: &str) -> Option<&str> {
    parse_slash_query_with_phrases(raw, &[])
}

pub fn parse_slash_query_with_phrases<'a>(
    raw: &'a str,
    phrases: &[ime_preferences::Phrase],
) -> Option<&'a str> {
    let body = raw.strip_prefix('/')?;
    if body
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"shici"))
    {
        let rest = &body[5..];
        return Some(rest.strip_prefix(['-', '_']).unwrap_or(rest));
    }
    if body
        .as_bytes()
        .get(..2)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"sc"))
    {
        let rest = &body[2..];
        if rest.is_empty() || rest.starts_with(['-', '_']) {
            return Some(rest.strip_prefix(['-', '_']).unwrap_or(rest));
        }
        if crate::symbols::has_slash_symbol_or_phrase_match(raw, phrases) {
            return None;
        }
        return Some(rest);
    }
    None
}

pub fn query_slash_candidates(
    index: &ClassicsIndex,
    raw: &str,
    subquery: &str,
    limit: usize,
    personal_boost: impl Fn(u64) -> u32,
) -> (Vec<DecodeCandidatePayload>, Vec<(u64, String)>) {
    let cap = limit.min(MAX_DECODE_CANDIDATES);
    if CLASSICS_OFF.load(Ordering::Relaxed) || cap == 0 {
        return (Vec::new(), Vec::new());
    }
    let entries = index.lookup_slash(subquery, cap);
    if entries.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let consumed = u16::try_from(raw.len()).unwrap_or(0);
    let mut ranked: Vec<(u32, usize, ClassicsEntry<'_>)> = entries
        .into_iter()
        .enumerate()
        .filter(|(_, e)| {
            !e.term.is_empty()
                && e.term.chars().count() <= MAX_DECODE_CANDIDATE_CHARS
                && e.term.len() <= MAX_DECODE_CANDIDATE_UTF8_BYTES
        })
        .map(|(ord, e)| {
            let sid = classics_stable_id(e.term, e.pinyin);
            (personal_boost(sid), ord, e)
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut payloads = Vec::with_capacity(ranked.len());
    let mut subtitles = Vec::new();
    for (idx, (_, _, e)) in ranked.into_iter().enumerate() {
        let stable_id = classics_stable_id(e.term, e.pinyin);
        payloads.push(DecodeCandidatePayload {
            stable_id,
            text: e.term.to_owned(),
            score: 1200.0 - (idx as f32),
            base_rank: idx as u8,
            consumed_input_bytes: consumed,
        });
        if let Some(src) = e.source {
            subtitles.push((stable_id, src.to_owned()));
        }
    }
    (payloads, subtitles)
}

#[allow(clippy::too_many_arguments)]
pub fn apply_abbr(
    index: &ClassicsIndex,
    raw_pinyin: &str,
    context: &str,
    has_whole_modern_abbreviation: bool,
    is_mixed_abbreviation: bool,
    decision_locked: bool,
    primary_promotion: Promotion,
    learned: impl Fn(&Candidate) -> bool,
    product_limit: usize,
    _page_size: usize,
    primary: &mut Vec<ProductDecodeCandidate>,
) -> (ApplyOutcome, Vec<u64>) {
    if CLASSICS_OFF.load(Ordering::Relaxed)
        || !(5..=12).contains(&raw_pinyin.len())
        || !raw_pinyin.bytes().all(|b| b.is_ascii_lowercase())
        || product_limit == 0
    {
        return (ApplyOutcome::None, Vec::new());
    }

    let entries = index.lookup_abbr(raw_pinyin);
    if entries.is_empty() {
        return (ApplyOutcome::None, Vec::new());
    }

    let mut ranked_entries = entries;
    ranked_entries.sort_by_key(|e| {
        let id = classics_stable_id(e.term, e.pinyin);
        let dummy = Candidate {
            stable_id: id,
            term: e.term.to_owned(),
            pinyin: e.pinyin.to_owned(),
            weight: entry_weight(e),
            score_kind: CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::RecallOnly,
            lexical_coverage: DecodedLexicalCoverage {
                covered_syllables: e.term.chars().count(),
                total_syllables: raw_pinyin.len(),
            },
            terms: Vec::new(),
            term_pinyin: Vec::new(),
        };
        (
            if learned(&dummy) { 0_u8 } else { 1_u8 },
            e.tier,
            if e.is_colloquial_alt { 1_u8 } else { 0_u8 },
            std::cmp::Reverse(e.popularity),
            e.entry_id,
        )
    });

    let first_is_learned = primary.first().is_some_and(|first| learned(&first.candidate));
    let literary_ctx = is_literary_context(index, context);
    let raw_len = raw_pinyin.len();

    let mut outcome = ApplyOutcome::None;
    let mut injected_ids = Vec::new();
    let mut inserted_count = 0_usize;

    for entry in ranked_entries {
        if inserted_count >= MAX_ABBR_PER_KEY_CANDIDATES {
            break;
        }
        if let Some(existing) = primary.iter_mut().find(|c| c.candidate.term == entry.term) {
            if existing.subtitle.is_none()
                && let Some(src) = entry.source
            {
                existing.subtitle = Some(src.to_owned());
                if outcome == ApplyOutcome::None {
                    outcome = ApplyOutcome::AnnotatedExisting;
                }
            }
            injected_ids.push(existing.candidate.stable_id);
            continue;
        }

        let n_han = entry.term.chars().count();
        let stable_id = classics_stable_id(entry.term, entry.pinyin);
        let cand = ProductDecodeCandidate {
            candidate: Candidate {
                stable_id,
                term: entry.term.to_owned(),
                pinyin: entry.pinyin.to_owned(),
                weight: entry_weight(&entry),
                score_kind: CandidateScoreKind::LexiconFrequency,
                source_role: LexiconLayerRole::RecallOnly,
                lexical_coverage: DecodedLexicalCoverage {
                    covered_syllables: n_han,
                    total_syllables: raw_len,
                },
                terms: vec![entry.term.to_owned()],
                term_pinyin: vec![entry.pinyin.to_owned()],
            },
            consumed_input_bytes: raw_len,
            subtitle: entry.source.map(str::to_owned),
        };
        let cand_is_learned = learned(&cand.candidate);

        let mixed_full_top0 = is_mixed_abbreviation
            && primary
                .first()
                .is_some_and(|c| c.consumed_input_bytes == raw_len);
        let mixed_top0_score = if mixed_full_top0 {
            primary[0].candidate.weight
        } else {
            f32::NEG_INFINITY
        };
        let iconic_mixed_cutoff = if raw_len <= 5 {
            6.5_f32
        } else {
            (raw_len as f32) * 1.45
        };
        let beats_mixed = !mixed_full_top0
            || (entry.popularity >= 245 && mixed_top0_score < iconic_mixed_cutoff)
            || (entry.popularity < 245 && mixed_top0_score < 0.0);

        let promote = inserted_count == 0
            && !decision_locked
            && primary_promotion == Promotion::None
            && !first_is_learned
            && (primary.is_empty()
                || cand_is_learned
                || literary_ctx
                || (!has_whole_modern_abbreviation && beats_mixed));

        if promote {
            primary.insert(0, cand);
            primary.truncate(product_limit);
            injected_ids.push(stable_id);
            inserted_count += 1;
            outcome = ApplyOutcome::Promoted;
            continue;
        }

        let insert_idx = (1 + inserted_count).min(primary.len());
        if insert_idx >= product_limit {
            continue;
        }
        primary.insert(insert_idx, cand);
        primary.truncate(product_limit);
        injected_ids.push(stable_id);
        inserted_count += 1;
        if outcome == ApplyOutcome::None {
            outcome = ApplyOutcome::Inserted;
        }
    }

    (outcome, injected_ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    pub(super) fn encode_synthetic(
        entries: &[(u8, ClassicsKind, u8, &str, &str, Option<&str>, &[&str])],
        continuations: &[(&str, &str, u16)],
    ) -> Vec<u8> {
        encode_synthetic_internal(false, entries, continuations, &[], &[])
    }

    pub(super) fn encode_synthetic_v2(
        entries: &[(u8, ClassicsKind, u8, &str, &str, Option<&str>, &[&str])],
        continuations: &[(&str, &str, u16)],
        abbrs: &[(&str, &[&str])],
        slashes: &[(&str, &[&str])],
    ) -> Vec<u8> {
        encode_synthetic_internal(true, entries, continuations, abbrs, slashes)
    }

    fn encode_synthetic_internal(
        v2: bool,
        entries: &[(u8, ClassicsKind, u8, &str, &str, Option<&str>, &[&str])],
        continuations: &[(&str, &str, u16)],
        abbrs: &[(&str, &[&str])],
        slashes: &[(&str, &[&str])],
    ) -> Vec<u8> {
        let mut blob = Vec::new();
        let mut intern = |s: &str| -> (u32, u16) {
            let off = blob.len() as u32;
            blob.extend_from_slice(s.as_bytes());
            (off, s.len() as u16)
        };

        let mut source_map: BTreeMap<String, u16> = BTreeMap::new();
        let mut sources: Vec<String> = Vec::new();
        let mut entry_recs = Vec::new();
        let mut text_to_id: BTreeMap<&str, u32> = BTreeMap::new();
        let mut pkey_map: BTreeMap<String, Vec<u32>> = BTreeMap::new();

        for (eid, &(tier, kind, pop, term, pinyin, source, alts)) in entries.iter().enumerate() {
            text_to_id.insert(term, eid as u32);
            let sid = match source {
                None => NO_SOURCE,
                Some(s) => {
                    if let Some(&id) = source_map.get(s) {
                        id
                    } else {
                        let id = sources.len() as u16;
                        sources.push(s.to_owned());
                        source_map.insert(s.to_owned(), id);
                        id
                    }
                }
            };
            let (t_off, t_len) = intern(term);
            let (p_off, p_len) = intern(pinyin);
            let meta = ((u16::from(tier) & 0x3) << 14)
                | ((kind as u16 & 0x7) << 11)
                | u16::from(pop);
            entry_recs.push((t_off, t_len, p_off, p_len, sid, meta));

            let ckey = pinyin.replace(' ', "");
            pkey_map.entry(ckey).or_default().push(eid as u32);
            for &alt in alts {
                let akey = alt.replace(' ', "");
                pkey_map
                    .entry(akey)
                    .or_default()
                    .push((eid as u32) | (1_u32 << 31));
            }
        }

        let mut pkeys = Vec::new();
        let mut prefs = Vec::new();
        for (k, refs) in &pkey_map {
            let (k_off, k_len) = intern(k);
            let first = prefs.len() as u32;
            prefs.extend_from_slice(refs);
            pkeys.push((k_off, k_len, first, refs.len() as u16));
        }

        let mut cont_grouped: BTreeMap<(u64, &str), Vec<(u32, u16)>> = BTreeMap::new();
        for &(prev, next, w) in continuations {
            let h = fnv1a64(prev.as_bytes());
            let nid = text_to_id[next];
            cont_grouped.entry((h, prev)).or_default().push((nid, w));
        }
        let mut ckeys = Vec::new();
        let mut ctgts = Vec::new();
        for ((h, prev), targets) in cont_grouped {
            let (p_off, p_len) = intern(prev);
            let first = ctgts.len() as u32;
            let count = targets.len() as u16;
            ctgts.extend(targets);
            ckeys.push((h, p_off, p_len, count, first));
        }

        let mut akeys = Vec::new();
        let mut arefs = Vec::new();
        let mut skeys = Vec::new();
        let mut srefs = Vec::new();
        if v2 {
            let mut abbr_map: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
            for &(k, terms) in abbrs {
                for &t in terms {
                    abbr_map.entry(k).or_default().push(text_to_id[t]);
                }
            }
            for (k, refs) in abbr_map {
                let (k_off, k_len) = intern(k);
                let first = arefs.len() as u32;
                let cnt = refs.len() as u16;
                arefs.extend(refs);
                akeys.push((k_off, k_len, first, cnt));
            }
            let mut slash_map: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
            for &(k, terms) in slashes {
                for &t in terms {
                    slash_map.entry(k).or_default().push(text_to_id[t]);
                }
            }
            for (k, refs) in slash_map {
                let (k_off, k_len) = intern(k);
                let first = srefs.len() as u32;
                let cnt = refs.len() as u16;
                srefs.extend(refs);
                skeys.push((k_off, k_len, first, cnt));
            }
        }

        let mut body = Vec::new();
        for (t_off, t_len, p_off, p_len, sid, meta) in entry_recs {
            body.extend_from_slice(&t_off.to_le_bytes());
            body.extend_from_slice(&t_len.to_le_bytes());
            body.extend_from_slice(&p_off.to_le_bytes());
            body.extend_from_slice(&p_len.to_le_bytes());
            body.extend_from_slice(&sid.to_le_bytes());
            body.extend_from_slice(&meta.to_le_bytes());
        }
        for s in &sources {
            let (off, len) = intern(s);
            body.extend_from_slice(&off.to_le_bytes());
            body.extend_from_slice(&len.to_le_bytes());
        }
        for (k_off, k_len, first, cnt) in &pkeys {
            body.extend_from_slice(&k_off.to_le_bytes());
            body.extend_from_slice(&k_len.to_le_bytes());
            body.extend_from_slice(&first.to_le_bytes());
            body.extend_from_slice(&cnt.to_le_bytes());
        }
        for r in &prefs {
            body.extend_from_slice(&r.to_le_bytes());
        }
        for (h, p_off, p_len, cnt, first) in &ckeys {
            body.extend_from_slice(&h.to_le_bytes());
            body.extend_from_slice(&p_off.to_le_bytes());
            body.extend_from_slice(&p_len.to_le_bytes());
            body.extend_from_slice(&cnt.to_le_bytes());
            body.extend_from_slice(&first.to_le_bytes());
        }
        for (nid, w) in &ctgts {
            body.extend_from_slice(&nid.to_le_bytes());
            body.extend_from_slice(&w.to_le_bytes());
            body.extend_from_slice(&0_u16.to_le_bytes());
        }
        if v2 {
            for (k_off, k_len, first, cnt) in &akeys {
                body.extend_from_slice(&k_off.to_le_bytes());
                body.extend_from_slice(&k_len.to_le_bytes());
                body.extend_from_slice(&first.to_le_bytes());
                body.extend_from_slice(&cnt.to_le_bytes());
            }
            for r in &arefs {
                body.extend_from_slice(&r.to_le_bytes());
            }
            for (k_off, k_len, first, cnt) in &skeys {
                body.extend_from_slice(&k_off.to_le_bytes());
                body.extend_from_slice(&k_len.to_le_bytes());
                body.extend_from_slice(&first.to_le_bytes());
                body.extend_from_slice(&cnt.to_le_bytes());
            }
            for r in &srefs {
                body.extend_from_slice(&r.to_le_bytes());
            }
        }
        body.extend_from_slice(&blob);

        let ver = if v2 { VERSION_V2 } else { VERSION_V1 };
        let mut header = Vec::with_capacity(HEADER_LEN + body.len());
        header.extend_from_slice(MAGIC);
        header.extend_from_slice(&ver.to_le_bytes());
        header.extend_from_slice(&crc32_ieee(&body).to_le_bytes());
        header.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        header.extend_from_slice(&(sources.len() as u32).to_le_bytes());
        header.extend_from_slice(&0_u32.to_le_bytes());
        header.extend_from_slice(&(pkeys.len() as u32).to_le_bytes());
        header.extend_from_slice(&(prefs.len() as u32).to_le_bytes());
        header.extend_from_slice(&(ckeys.len() as u32).to_le_bytes());
        header.extend_from_slice(&(ctgts.len() as u32).to_le_bytes());
        if v2 {
            header.extend_from_slice(&(akeys.len() as u32).to_le_bytes());
            header.extend_from_slice(&(arefs.len() as u32).to_le_bytes());
            header.extend_from_slice(&(skeys.len() as u32).to_le_bytes());
            header.extend_from_slice(&(srefs.len() as u32).to_le_bytes());
            header.extend_from_slice(&0_u32.to_le_bytes());
        } else {
            header.extend_from_slice(&[0_u8; 20]);
        }
        header.extend_from_slice(&body);
        header
    }

    fn make_cand(term: &str, pinyin: &str, terms: &[&str], consumed: usize) -> ProductDecodeCandidate {
        ProductDecodeCandidate {
            candidate: Candidate {
                stable_id: stable_candidate_id(term, pinyin),
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight: 10.0,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: DecodedLexicalCoverage {
                    covered_syllables: terms.len(),
                    total_syllables: terms.len(),
                },
                terms: terms.iter().map(|s| (*s).to_owned()).collect(),
                term_pinyin: terms.iter().map(|_| "x".to_owned()).collect(),
            },
            consumed_input_bytes: consumed,
            subtitle: None,
        }
    }

    #[test]
    fn binary_roundtrip_dual_readings_and_crc_check() {
        let bytes = encode_synthetic(
            &[
                (
                    1,
                    ClassicsKind::Verse,
                    250,
                    "远上寒山石径斜",
                    "yuan shang han shan shi jing xie",
                    Some("杜牧·山行"),
                    &["yuan shang han shan shi jing xia"],
                ),
                (
                    1,
                    ClassicsKind::Verse,
                    250,
                    "落霞与孤鹜齐飞",
                    "luo xia yu gu wu qi fei",
                    Some("王勃·滕王阁序"),
                    &[],
                ),
                (
                    1,
                    ClassicsKind::Verse,
                    250,
                    "秋水共长天一色",
                    "qiu shui gong chang tian yi se",
                    Some("王勃·滕王阁序"),
                    &[],
                ),
            ],
            &[("落霞与孤鹜齐飞", "秋水共长天一色", 250)],
        );
        let idx = ClassicsIndex::from_bytes(bytes.clone()).unwrap();
        assert_eq!(idx.entry_count(), 3);
        let canon = idx.lookup("yuanshanghanshanshijingxie");
        assert_eq!(canon.len(), 1);
        assert_eq!(canon[0].term, "远上寒山石径斜");
        assert!(!canon[0].is_colloquial_alt);
        let alt = idx.lookup("yuanshanghanshanshijingxia");
        assert_eq!(alt.len(), 1);
        assert_eq!(alt[0].term, "远上寒山石径斜");
        assert!(alt[0].is_colloquial_alt);

        let cont = predict_continuations(&idx, "", "落霞与孤鹜齐飞，", "", 4);
        assert_eq!(cont.len(), 1);
        assert_eq!(cont[0].text, "秋水共长天一色");
        assert_eq!(cont[0].subtitle.as_deref(), Some("王勃·滕王阁序"));

        let mut corrupt = bytes;
        let last = corrupt.len() - 1;
        corrupt[last] ^= 0xFF;
        assert!(ClassicsIndex::from_bytes(corrupt).is_none());
    }

    #[test]
    fn rare_char_verse_promotes_even_when_modern_lm_returns_unk() {
        let bytes = encode_synthetic(
            &[(
                1,
                ClassicsKind::Verse,
                250,
                "落霞与孤鹜齐飞",
                "luo xia yu gu wu qi fei",
                Some("王勃·滕王阁序"),
                &[],
            )],
            &[],
        );
        let idx = ClassicsIndex::from_bytes(bytes).unwrap();
        let raw = "luoxiayuguwuqifei";
        let mut primary = vec![
            make_cand("落下与购物起飞", "luo xia yu gou wu qi fei", &["落下", "与", "购物", "起飞"], raw.len()),
            make_cand("落", "luo", &["落"], 3),
        ];
        // Modern scorer returns UNK=true for classical verse AND moderate score for modern garbage!
        let mut scorer = |_ctx: &str, text: &str| -> (f64, bool) {
            if text.contains('鹜') {
                (-99.0, true)
            } else {
                (-22.0, false)
            }
        };
        let (outcome, ids) = apply(
            &idx,
            raw,
            "",
            CandidateResolutionKind::Decoded,
            DecodeResolutionKind::Decoded,
            0,
            false,
            Promotion::None,
            |_| false,
            Some(&mut scorer),
            12,
            5,
            &mut primary,
        );
        assert_eq!(outcome, ApplyOutcome::Promoted);
        assert_eq!(ids.len(), 1);
        assert_eq!(primary[0].candidate.term, "落霞与孤鹜齐飞");
        assert_eq!(primary[0].subtitle.as_deref(), Some("王勃·滕王阁序"));
        assert_eq!(primary[1].candidate.term, "落下与购物起飞");
    }

    #[test]
    fn modern_two_char_exact_word_is_never_hijacked() {
        let bytes = encode_synthetic(
            &[(
                3,
                ClassicsKind::Entity,
                200,
                "妙玉",
                "miao yu",
                Some("红楼梦"),
                &[],
            )],
            &[],
        );
        let idx = ClassicsIndex::from_bytes(bytes).unwrap();
        let raw = "miaoyu";
        let mut primary = vec![
            make_cand("庙宇", "miao yu", &["庙宇"], raw.len()),
            make_cand("妙语", "miao yu", &["妙语"], raw.len()),
            make_cand("苗圃", "miao pu", &["苗圃"], raw.len()),
            make_cand("秒", "miao", &["秒"], 4),
            make_cand("描", "miao", &["描"], 4),
            make_cand("渺", "miao", &["渺"], 4),
        ];
        let (outcome, _) = apply(
            &idx,
            raw,
            "",
            CandidateResolutionKind::Exact,
            DecodeResolutionKind::Exact,
            0,
            false,
            Promotion::None,
            |_| false,
            None,
            12,
            5,
            &mut primary,
        );
        assert_eq!(outcome, ApplyOutcome::Inserted);
        assert_eq!(primary[0].candidate.term, "庙宇");
        assert_eq!(primary[5].candidate.term, "妙玉");
    }

    #[test]
    fn real_cnime_classics_bin_loads_and_evaluates_continuations() {
        let bin_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets")
            .join("lexicon")
            .join("cnime-classics.bin");
        if !bin_path.is_file() {
            return;
        }
        let idx = ClassicsIndex::load_from_path(&bin_path).expect("valid cnime-classics.bin");
        assert!(idx.entry_count() >= 50_000);

        // Verify polyphone dual reading, story entities, and continuations
        assert_eq!(
            idx.lookup("yuanshanghanshanshijingxia")[0].term,
            "远上寒山石径斜"
        );
        assert_eq!(
            idx.lookup("yijihongchenfeizixiao")[0].term,
            "一骑红尘妃子笑"
        );
        assert_eq!(
            idx.lookup("yiqihongchenfeizixiao")[0].term,
            "一骑红尘妃子笑"
        );
        assert_eq!(idx.lookup("xiaoxiangguan")[0].term, "潇湘馆");
        assert_eq!(idx.lookup("husanniang")[0].term, "扈三娘");
        assert_eq!(idx.lookup("laohudabuzhao")[0].term, "老虎打不着");
        assert_eq!(idx.lookup("zhimakaimen")[0].term, "芝麻开门");
        assert_eq!(idx.lookup("zhimakaimen")[0].source, Some("一千零一夜"));
        assert_eq!(
            idx.lookup("qiuchuluqiuhanshuangjiang")[0].term,
            "秋处露秋寒霜降"
        );
        assert_eq!(idx.lookup("qinglongyanyuedao")[0].term, "青龙偃月刀");
        assert_eq!(idx.lookup("doufuxiaotanzhong")[0].term, "都付笑谈中");

        let cont1 = predict_continuations(&idx, "", "落霞与孤鹜齐飞", "", 4);
        assert_eq!(cont1[0].text, "秋水共长天一色");
        let cont2 = predict_continuations(&idx, "落霞与孤鹜齐飞", "，", "落霞与孤鹜齐飞，", 4);
        assert_eq!(cont2[0].text, "秋水共长天一色");

        let c_tiger = predict_continuations(&idx, "", "一二三四五", "", 4);
        assert_eq!(c_tiger[0].text, "上山打老虎");
        assert_eq!(c_tiger[0].subtitle.as_deref(), Some("传统童谣"));
        assert_eq!(
            predict_continuations(&idx, "", "上山打老虎", "", 4)[0].text,
            "老虎打不着"
        );
        assert_eq!(
            predict_continuations(&idx, "", "老虎打不着", "", 4)[0].text,
            "打到小松鼠"
        );
        assert_eq!(
            predict_continuations(&idx, "", "泥菩萨过江", "", 4)[0].text,
            "自身难保"
        );
        assert_eq!(
            predict_continuations(&idx, "", "外甥打灯笼", "", 4)[0].text,
            "照旧"
        );
        assert_eq!(
            predict_continuations(&idx, "", "春雨惊春清谷天", "", 4)[0].text,
            "夏满芒夏暑相连"
        );
        assert_eq!(
            predict_continuations(&idx, "", "先天下之忧而忧", "", 4)[0].text,
            "后天下之乐而乐"
        );
        assert_eq!(idx.lookup("jijifujiji")[0].term, "唧唧复唧唧");
        assert_eq!(idx.lookup("xingxingchongxingxing")[0].term, "行行重行行");
        assert_eq!(idx.lookup("wenqunadeqingruxu")[0].term, "问渠那得清如许");
        assert_eq!(
            predict_continuations(&idx, "", "唧唧复唧唧", "", 4)[0].text,
            "木兰当户织"
        );
        assert_eq!(
            predict_continuations(&idx, "", "雄兔脚扑朔", "", 4)[0].text,
            "雌兔眼迷离"
        );
        assert_eq!(
            predict_continuations(&idx, "", "孔雀东南飞", "", 4)[0].text,
            "五里一徘徊"
        );
        assert_eq!(
            predict_continuations(&idx, "", "天苍苍", "", 4)[0].text,
            "野茫茫"
        );
        assert_eq!(
            predict_continuations(&idx, "", "天长地久有时尽", "", 4)[0].text,
            "此恨绵绵无绝期"
        );
        assert_eq!(
            predict_continuations(&idx, "", "学而时习之", "", 4)[0].text,
            "不亦说乎"
        );
        assert_eq!(
            predict_continuations(&idx, "", "三人行", "", 4)[0].text,
            "必有我师焉"
        );
        assert_eq!(
            predict_continuations(&idx, "", "天地玄黄", "", 4)[0].text,
            "宇宙洪荒"
        );
        assert_eq!(
            predict_continuations(&idx, "", "弟子规", "", 4)[0].text,
            "圣人训"
        );
        assert_eq!(
            predict_continuations(&idx, "", "云对雨", "", 4)[0].text,
            "雪对风"
        );
        assert_eq!(
            predict_continuations(&idx, "", "天对地", "", 4)[0].text,
            "雨对风"
        );
        assert_eq!(
            predict_continuations(&idx, "", "吃葡萄不吐葡萄皮", "", 4)[0].text,
            "不吃葡萄倒吐葡萄皮"
        );
        assert_eq!(
            predict_continuations(&idx, "", "朝霞不出门", "", 4)[0].text,
            "晚霞行千里"
        );
        assert_eq!(
            predict_continuations(&idx, "", "天增岁月人增寿", "", 4)[0].text,
            "春满乾坤福满门"
        );

        let eval_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("..")
            .join("..")
            .join("cnime-research")
            .join("experiments")
            .join("classics-layer-20261217")
            .join("cases")
            .join("classics-eval-v1.jsonl");
        if eval_path.is_file() {
            let text = std::fs::read_to_string(&eval_path).unwrap();
            let mut total = 0_usize;
            let mut top1 = 0_usize;
            let mut any = 0_usize;
            for line in text.lines() {
                if !line.contains("\"C_continuation\"") {
                    continue;
                }
                let prev = extract_json_str(line, "prev");
                let expected = extract_json_str(line, "expected");
                if prev.is_empty() || expected.is_empty() {
                    continue;
                }
                total += 1;
                let hits = predict_continuations(&idx, "", &prev, &prev, 4);
                if hits.first().is_some_and(|h| h.text == expected) {
                    top1 += 1;
                }
                if hits.iter().any(|h| h.text == expected) {
                    any += 1;
                }
            }
        assert!(total >= 50, "expected >= 50 C_continuation cases, got {total}");
        assert!(
            top1 * 100 >= total * 90,
            "C_continuation top1 {top1}/{total} < 90%"
        );
        assert_eq!(any, total, "C_continuation recall {any}/{total}");
        }

        // Verify M3 AbbrIndex & SlashIndex against real cnime-classics.bin
        assert_eq!(idx.lookup_abbr("cqmyg")[0].term, "床前明月光");
        assert_eq!(idx.lookup_abbr("lxygwqf")[0].term, "落霞与孤鹜齐飞");
        assert_eq!(idx.lookup_abbr("qsgctys")[0].term, "秋水共长天一色");
        assert_eq!(idx.lookup_abbr("ssdlh")[0].term, "上山打老虎");
        assert_eq!(idx.lookup_abbr("yqhcfzx")[0].term, "一骑红尘妃子笑");
        assert_eq!(idx.lookup_abbr("yjhcfzx")[0].term, "一骑红尘妃子笑");

        assert!(!idx.lookup_slash("", 10).is_empty());
        assert!(idx.lookup_slash("libai", 20).iter().any(|e| e.term == "床前明月光"));
        assert!(idx.lookup_slash("lb", 20).iter().any(|e| e.term == "天生我材必有用"));
        assert!(idx.lookup_slash("lib", 10).iter().any(|e| e.source == Some("李白·静夜思")));
        assert!(idx.lookup_slash("hongloumeng", 10).iter().any(|e| e.term == "满纸荒唐言"));
        assert!(idx.lookup_slash("yue", 20).iter().any(|e| e.term.contains('月')));
        assert!(
            idx.lookup_slash("libai-yue", 10)
                .iter()
                .any(|e| e.term.contains('月') && e.source.is_some_and(|s| s.contains("李白")))
        );
        assert!(parse_slash_query("/scream").is_none());
    }

    #[test]
    fn abbr_index_protects_whole_modern_abbreviation_and_promotes_unmatched() {
        let bytes = encode_synthetic_v2(
            &[
                (
                    1,
                    ClassicsKind::Verse,
                    250,
                    "鼓角高城上",
                    "gu jiao gao cheng shang",
                    Some("杜甫·阁夜"),
                    &[],
                ),
                (
                    1,
                    ClassicsKind::Verse,
                    250,
                    "床前明月光",
                    "chuang qian ming yue guang",
                    Some("李白·静夜思"),
                    &[],
                ),
                (
                    1,
                    ClassicsKind::Verse,
                    240,
                    "大江溯轻舟",
                    "da jiang su qing zhou",
                    Some("韦应物·送杨氏女"),
                    &[],
                ),
                (
                    1,
                    ClassicsKind::Verse,
                    250,
                    "正单衣试酒",
                    "zheng dan yi shi jiu",
                    Some("周邦彦·花犯"),
                    &[],
                ),
                (
                    1,
                    ClassicsKind::Verse,
                    250,
                    "晚风拂柳笛声残",
                    "wan feng fu liu di sheng can",
                    Some("李叔同·送别"),
                    &[],
                ),
            ],
            &[],
            &[
                ("cqmyg", &["床前明月光"]),
                ("djsqz", &["大江溯轻舟"]),
                ("gjgcs", &["鼓角高城上"]),
                ("wffldsc", &["晚风拂柳笛声残"]),
                ("zdysj", &["正单衣试酒"]),
            ],
            &[
                ("", &["床前明月光", "鼓角高城上"]),
                ("libai", &["床前明月光"]),
                ("yue", &["床前明月光"]),
            ],
        );
        let idx = ClassicsIndex::from_bytes(bytes).unwrap();

        // 1. Whole modern abbreviation keeps modern Top-1 and inserts classics in slot 1.
        let mut modern_primary = vec![make_cand("高级工程师", "gao ji gong cheng shi", &["高级工程师"], 5)];
        let (outcome, ids) = apply_abbr(
            &idx,
            "gjgcs",
            "",
            true,
            false,
            false,
            Promotion::None,
            |_| false,
            12,
            5,
            &mut modern_primary,
        );
        assert_eq!(outcome, ApplyOutcome::Inserted);
        assert_eq!(ids.len(), 1);
        assert_eq!(modern_primary[0].candidate.term, "高级工程师");
        assert_eq!(modern_primary[1].candidate.term, "鼓角高城上");
        assert_eq!(modern_primary[1].subtitle.as_deref(), Some("杜甫·阁夜"));

        // 2. Non-whole / mixed partial abbreviation promotes classics to Top-1 while keeping modern below.
        let mut mixed_primary = vec![make_cand("凑齐某", "cou qi mou", &["凑齐某"], 3)];
        let (outcome2, _) = apply_abbr(
            &idx,
            "cqmyg",
            "",
            false,
            false,
            false,
            Promotion::None,
            |_| false,
            12,
            5,
            &mut mixed_primary,
        );
        assert_eq!(outcome2, ApplyOutcome::Promoted);
        assert_eq!(mixed_primary[0].candidate.term, "床前明月光");
        assert_eq!(mixed_primary[0].subtitle.as_deref(), Some("李白·静夜思"));
        assert_eq!(mixed_primary[1].candidate.term, "凑齐某");

        // 2b. Full-span mixed_abbreviation gating thresholds:
        // Bulk / anthology Tier-1 (pop=240 < 245) vs full-span primary[0] with weight=1.5 (>= 0.0) -> Inserted at slot 1
        let mut bulk_guard = vec![make_cand("第九十七章", "di jiu shi qi zhang", &["第九", "十七", "章"], 5)];
        bulk_guard[0].candidate.weight = 1.5;
        let (out_bulk, _) = apply_abbr(
            &idx,
            "djsqz",
            "",
            false,
            true,
            false,
            Promotion::None,
            |_| false,
            12,
            5,
            &mut bulk_guard,
        );
        assert_eq!(out_bulk, ApplyOutcome::Inserted);
        assert_eq!(bulk_guard[0].candidate.term, "第九十七章");
        assert_eq!(bulk_guard[1].candidate.term, "大江溯轻舟");

        // Iconic Tier-1 (pop=250) vs full-span primary[0] with weight=12.7 (>= 6.5) -> Inserted at slot 1
        let mut iconic_guard = vec![make_cand("自定义事件", "zi ding yi shi jian", &["自定义", "事件"], 5)];
        iconic_guard[0].candidate.weight = 12.7;
        let (out_iconic_guard, _) = apply_abbr(
            &idx,
            "zdysj",
            "",
            false,
            true,
            false,
            Promotion::None,
            |_| false,
            12,
            5,
            &mut iconic_guard,
        );
        assert_eq!(out_iconic_guard, ApplyOutcome::Inserted);
        assert_eq!(iconic_guard[0].candidate.term, "自定义事件");
        assert_eq!(iconic_guard[1].candidate.term, "正单衣试酒");

        // Iconic Tier-1 (pop=250, len=5) vs full-span primary[0] with weight=4.2 (< 6.5) -> Promoted to Top-1
        let mut iconic_weak = vec![make_cand("从前明月光", "cong qian ming yue guang", &["从前", "明月", "光"], 5)];
        iconic_weak[0].candidate.weight = 4.2;
        let (out_iconic_promote, _) = apply_abbr(
            &idx,
            "cqmyg",
            "",
            false,
            true,
            false,
            Promotion::None,
            |_| false,
            12,
            5,
            &mut iconic_weak,
        );
        assert_eq!(out_iconic_promote, ApplyOutcome::Promoted);
        assert_eq!(iconic_weak[0].candidate.term, "床前明月光");
        assert_eq!(iconic_weak[1].candidate.term, "从前明月光");

        // Iconic Tier-1 (pop=250, len=7) vs full-span primary[0] with weight=9.3 (< 7 * 1.45 = 10.15) -> Promoted to Top-1
        let mut iconic_seven = vec![make_cand("违反法律第三次", "wei fan fa lv di san ci", &["违反", "法律", "第三次"], 7)];
        iconic_seven[0].candidate.weight = 9.3;
        let (out_iconic_seven, _) = apply_abbr(
            &idx,
            "wffldsc",
            "",
            false,
            true,
            false,
            Promotion::None,
            |_| false,
            12,
            5,
            &mut iconic_seven,
        );
        assert_eq!(out_iconic_seven, ApplyOutcome::Promoted);
        assert_eq!(iconic_seven[0].candidate.term, "晚风拂柳笛声残");
        assert_eq!(iconic_seven[1].candidate.term, "违反法律第三次");

        // 3. `/sc` parser & slash lookup checks
        assert_eq!(parse_slash_query("/sc"), Some(""));
        assert_eq!(parse_slash_query("/shici"), Some(""));
        assert_eq!(parse_slash_query("/sc-libai"), Some("libai"));
        assert_eq!(parse_slash_query("/sc_libai"), Some("libai"));
        assert_eq!(parse_slash_query("/shici-libai"), Some("libai"));
        assert_eq!(parse_slash_query("/sclibai"), Some("libai"));
        assert_eq!(parse_slash_query("/scre"), None);
        assert_eq!(parse_slash_query("/screa"), None);
        assert_eq!(parse_slash_query("/scream"), None);
        assert_eq!(idx.lookup_slash("libai-yue", 8)[0].term, "床前明月光");
        assert_eq!(idx.lookup_slash("lib", 8)[0].term, "床前明月光");
    }

    #[test]
    fn lookup_slash_past_last_key_in_minimal_v2_index_does_not_panic() {
        let bytes = encode_synthetic_v2(
            &[(
                1,
                ClassicsKind::Verse,
                250,
                "床前明月光",
                "chuang qian ming yue guang",
                Some("李白·静夜思"),
                &[],
            )],
            &[],
            &[],
            &[("libai", &["床前明月光"])],
        );
        let idx = ClassicsIndex::from_bytes(bytes).expect("minimal 1-key v2 index parses");
        assert!(idx.lookup_slash("zzzzzz", 8).is_empty());
        assert_eq!(idx.lookup_slash("libai", 8)[0].term, "床前明月光");
    }

    #[test]
    fn parse_slash_query_yields_implicit_sc_prefix_to_symbols_and_custom_phrases() {
        assert_eq!(parse_slash_query("/sc"), Some(""));
        assert_eq!(parse_slash_query("/shici"), Some(""));
        assert_eq!(parse_slash_query("/sc-re"), Some("re"));
        assert_eq!(parse_slash_query("/sc_re"), Some("re"));
        assert_eq!(parse_slash_query("/shicire"), Some("re"));
        assert_eq!(parse_slash_query("/scre"), None);
        assert_eq!(parse_slash_query("/screa"), None);
        assert_eq!(parse_slash_query("/scream"), None);

        let custom = [ime_preferences::Phrase {
            code: "/scwork".to_owned(),
            text: "工作模板".to_owned(),
        }];
        assert_eq!(parse_slash_query_with_phrases("/scw", &custom), None);
        assert_eq!(parse_slash_query_with_phrases("/scwork", &custom), None);
        // Explicit `/sc-*` still routes to classics even if custom `/scwork` exists.
        assert_eq!(
            parse_slash_query_with_phrases("/sc-work", &custom),
            Some("work")
        );
    }

    fn extract_json_str(line: &str, key: &str) -> String {
        let pat = format!("\"{key}\": \"");
        let Some(start) = line.find(&pat) else {
            return String::new();
        };
        let rest = &line[start + pat.len()..];
        let Some(end) = rest.find('"') else {
            return String::new();
        };
        rest[..end].to_owned()
    }
}
