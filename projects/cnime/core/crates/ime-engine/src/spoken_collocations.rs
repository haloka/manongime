#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;

pub const CNIMESC1_MAGIC: &[u8; 8] = b"CNIMESC1";
pub const CNIMESC1_VERSION: u32 = 1;
pub const CNIMESC1_HEADER_BYTES: usize = 64;
pub const SYLLABLE_RECORD_BYTES: usize = 8;
pub const PHRASE_RECORD_BYTES: usize = 24;
pub const VO_SKIP_RECORD_BYTES: usize = 16;

pub const MAX_SYLLABLE_COUNT: usize = 1_024;
pub const MAX_PHRASE_RECORD_COUNT: usize = 500_000;
pub const MAX_VO_SKIP_RECORD_COUNT: usize = 100_000;
pub const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;

pub const PHRASE_FLAG_ALLOW_STAGE1_RECALL: u8 = 0x01;
pub const PHRASE_FLAG_SUBSTR_SLANG_GUARD: u8 = 0x02;
const PHRASE_ALLOWED_FLAGS_MASK: u8 =
    PHRASE_FLAG_ALLOW_STAGE1_RECALL | PHRASE_FLAG_SUBSTR_SLANG_GUARD;

pub const MAX_VO_SKIP_BONUS: f32 = 5.2;
const MAX_VO_SKIP_GENERAL_BONUS: f32 = 3.4;
const MAX_VO_SKIP_UNMARKED_BONUS: f32 = 1.8;

const FNV1A64_OFFSET_BASIS: u64 = 0xCBF2_9CE4_8422_2325;
const FNV1A64_PRIME: u64 = 0x0000_0100_0000_01B3;

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum RegisterTier {
    Neutral = 0,
    ColloquialInformal = 1,
    BluntEmotionalSlang = 2,
}

impl RegisterTier {
    #[must_use]
    pub fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Neutral),
            1 => Some(Self::ColloquialInformal),
            2 => Some(Self::BluntEmotionalSlang),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpokenPhraseHit<'a> {
    pub reading: &'a str,
    pub surface: &'a str,
    pub register_tier: RegisterTier,
    pub llr_nats: f32,
    pub allow_stage1_recall: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SeparableVoHit {
    pub v_char: char,
    pub o_char: char,
    pub max_gap_syls: u8,
    pub register_tier: RegisterTier,
    pub pmi_nats: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SeparableVoMatch {
    pub bonus: f32,
    pub v_char: char,
    pub o_char: char,
    pub v_syl_pos: usize,
    pub o_syl_pos: usize,
    pub v_is_single: bool,
    pub o_is_single: bool,
    pub has_explicit_intervening: bool,
}

impl SeparableVoMatch {
    #[must_use]
    pub fn single_anchor_count(self) -> usize {
        if self.bonus <= 0.0 {
            0
        } else {
            usize::from(self.v_is_single) + usize::from(self.o_is_single)
        }
    }
}

/// Source record used to encode or synthesize a `CNIMESC1` v1 index.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpokenPhraseSourceRecord {
    pub reading: String,
    pub surface: String,
    pub register_tier: RegisterTier,
    pub flags: u8,
    pub llr_q20: i8,
}

/// Source record for a separable `V…O` skip pair in `CNIMESC1` v1.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SeparableVoSourceRecord {
    pub v_char: char,
    pub o_char: char,
    pub v_syl: String,
    pub o_syl: String,
    pub max_gap_syls: u8,
    pub register_tier: RegisterTier,
    pub pmi_centinats: i16,
}

pub trait SpokenCollocationScorer: Send + Sync {
    /// Zero-allocation prefilter: returns whether `reading_space_sep` has at least one non-slang
    /// positive-LLR phrase record.
    fn has_reading(&self, _reading_space_sep: &str) -> bool {
        true
    }

    /// Zero-allocation prefilter: returns whether the syllable sequence contains any valid
    /// non-slang separable `(v_syl, o_syl)` pair within `max_gap_syls`.
    fn has_any_vo_pair(&self, _syls: &[&str]) -> bool {
        true
    }

    /// Collects all non-slang separable `(i, j, SeparableVoHit)` pairs for `syls` in one pass,
    /// enabling zero-binary-search evaluation across every candidate sharing the same pinyin.
    fn collect_vo_pairs_for_syls(
        &self,
        syls: &[&str],
        out: &mut Vec<(usize, usize, SeparableVoHit)>,
    ) {
        out.clear();
        let n = syls.len();
        if n < 3 {
            return;
        }
        let mut hits = Vec::new();
        for i in 0..n.saturating_sub(2) {
            let max_j = (i + 7).min(n - 1);
            for j in (i + 2)..=max_j {
                let gap = j - i - 1;
                self.lookup_vo_skip_pairs(syls[i], syls[j], &mut hits);
                for &hit in &hits {
                    if hit.register_tier != RegisterTier::BluntEmotionalSlang
                        && gap <= usize::from(hit.max_gap_syls)
                        && hit.pmi_nats > 0.0
                    {
                        out.push((i, j, hit));
                    }
                }
            }
        }
    }

    /// Exact reading + surface LLR lookup; Tier 2 always returns `(0.0, BluntEmotionalSlang)`.
    fn phrase_llr_bonus(&self, reading_space_sep: &str, surface: &str) -> (f32, RegisterTier);

    /// Optional full record lookup for exact reading + surface (includes `allow_stage1_recall`).
    fn phrase_record(&self, reading_space_sep: &str, surface: &str) -> Option<SpokenPhraseHit<'_>> {
        let (llr_nats, register_tier) = self.phrase_llr_bonus(reading_space_sep, surface);
        if llr_nats == 0.0 && register_tier == RegisterTier::Neutral {
            None
        } else {
            Some(SpokenPhraseHit {
                reading: "",
                surface: "",
                register_tier,
                llr_nats,
                allow_stage1_recall: false,
            })
        }
    }

    /// Queries all non-slang records under `reading_space_sep` with `allow_stage1_recall == true`.
    fn lookup_recall_phrases<'a>(
        &'a self,
        reading_space_sep: &str,
        out: &mut Vec<SpokenPhraseHit<'a>>,
    );

    /// Queries all non-slang separable `V…O` candidate records for `(v_syl, o_syl)`.
    fn lookup_vo_skip_pairs(&self, v_syl: &str, o_syl: &str, out: &mut Vec<SeparableVoHit>);

    /// Evaluates the maximum valid separable `V…O` skip bonus across one candidate path (`<= 3.4`).
    fn separable_vo_skip_bonus(&self, terms: &[String], term_pinyin: &[String]) -> f32;

    /// Evaluates the best separable `V…O` skip match alongside anchor positions, single-char flags,
    /// and whether an explicit intervening morpheme was present.
    fn separable_vo_skip_bonus_and_anchors(
        &self,
        terms: &[String],
        term_pinyin: &[String],
    ) -> SeparableVoMatch {
        SeparableVoMatch {
            bonus: self.separable_vo_skip_bonus(terms, term_pinyin),
            ..SeparableVoMatch::default()
        }
    }

    /// L4: returns whether `text` matches a `BluntEmotionalSlang` entry (exact or `SUBSTR_SLANG_GUARD`).
    fn is_blunt_emotional_slang_blocked(&self, text: &str) -> bool;

    /// Allows test ablations to disable Stage-1 recall while retaining scoring and L4 filtering.
    fn allows_stage1_recall(&self) -> bool {
        true
    }
}

#[derive(Clone, Copy, Debug)]
struct StoredPhraseRecord {
    reading_hash: u64,
    reading_off: u32,
    surface_off: u32,
    reading_len: u16,
    surface_len: u16,
    register_tier: RegisterTier,
    flags: u8,
    llr_q20: i8,
    _syllable_count: u8,
}

#[derive(Clone, Copy, Debug)]
struct StoredVoSkipRecord {
    v_char: char,
    o_char: char,
    v_syl: u16,
    o_syl: u16,
    max_gap_syls: u8,
    register_tier: RegisterTier,
    pmi_centinats: i16,
}

#[derive(Clone, Debug)]
pub struct SpokenCollocationsIndex {
    syllables: Vec<Box<str>>,
    syl_to_id: HashMap<Box<str>, u16>,
    phrases: Vec<StoredPhraseRecord>,
    phrase_ranges_by_hash: HashMap<u64, (u32, u32)>,
    vo_skips: Vec<StoredVoSkipRecord>,
    vo_v_present: Vec<bool>,
    vo_ranges_by_pair: HashMap<u32, (u32, u32)>,
    blob: Vec<u8>,
    slang_exact: HashSet<Box<str>>,
    slang_substr_by_first: HashMap<char, Vec<Box<str>>>,
}

#[must_use]
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = FNV1A64_OFFSET_BASIS;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV1A64_PRIME);
    }
    hash
}

#[must_use]
pub fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320_u32 & mask);
        }
    }
    !crc
}

#[must_use]
pub fn is_cjk_han(ch: char) -> bool {
    matches!(ch as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF)
}

#[must_use]
fn is_valid_ascii_syllable(s: &str) -> bool {
    (1..=6).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase())
}

#[must_use]
fn is_vo_aspect_complement(ch: char) -> bool {
    matches!(
        ch,
        '了' | '过'
            | '着'
            | '得'
            | '完'
            | '好'
            | '到'
            | '上'
            | '下'
            | '起'
            | '出'
            | '开'
            | '不'
            | '没'
            | '尽'
            | '光'
            | '掉'
            | '坏'
            | '破'
            | '透'
            | '死'
            | '够'
            | '满'
            | '成'
            | '住'
            | '来'
            | '去'
            | '回'
            | '进'
            | '散'
            | '翻'
            | '乱'
            | '错'
            | '清'
            | '懂'
            | '通'
            | '熟'
            | '稳'
            | '定'
            | '走'
            | '跑'
    )
}

#[must_use]
fn is_vo_v_follower(ch: char) -> bool {
    is_vo_aspect_complement(ch)
        || matches!(
            ch,
            '什' | '么'
                | '啥'
                | '哪'
                | '怎'
                | '个'
                | '一'
                | '两'
                | '三'
                | '几'
                | '半'
                | '点'
                | '些'
                | '多'
                | '少'
        )
}

#[must_use]
fn is_vo_explicit_intervening_morpheme(ch: char) -> bool {
    is_vo_v_follower(ch) || matches!(ch, '这' | '那' | '种' | '样')
}

#[must_use]
fn is_vo_o_prefix_morpheme(ch: char) -> bool {
    matches!(
        ch,
        '了' | '过'
            | '着'
            | '一'
            | '两'
            | '三'
            | '几'
            | '半'
            | '点'
            | '些'
            | '个'
            | '次'
            | '顿'
            | '场'
            | '番'
            | '阵'
            | '大'
            | '小'
            | '好'
            | '长'
            | '短'
            | '老'
            | '新'
            | '真'
            | '假'
            | '白'
            | '黑'
            | '暗'
            | '明'
            | '冷'
            | '热'
            | '满'
            | '全'
            | '多'
            | '少'
            | '不'
            | '没'
            | '这'
            | '那'
            | '种'
            | '样'
            | '什'
            | '啥'
            | '很'
            | '太'
    )
}

fn invalid_data(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// Strong verbal separable intervening morphemes (aspect, negation, interrogative, core
/// directional/resultative complements) warrant full `3.1x` scaling up to `MAX_VO_SKIP_BONUS`
/// (`5.2`) so genuine separable `V…O` constructions overcome single-char lexical frequency skew.
#[must_use]
fn is_vo_strong_verbal_intervening(ch: char) -> bool {
    matches!(
        ch,
        '不' | '没'
            | '什'
            | '么'
            | '啥'
            | '哪'
            | '怎'
            | '了'
            | '过'
            | '着'
            | '得'
            | '下'
            | '来'
            | '去'
            | '完'
            | '住'
            | '到'
            | '出'
            | '起'
            | '掉'
            | '光'
            | '尽'
    )
}

#[must_use]
fn score_vo_bonus(raw_pmi: f32, mid: &[char]) -> (f32, bool) {
    let mut has_strong = false;
    let mut has_explicit = false;
    for &c in mid {
        if is_vo_strong_verbal_intervening(c) {
            has_strong = true;
            has_explicit = true;
            break;
        }
        if is_vo_explicit_intervening_morpheme(c) {
            has_explicit = true;
        }
    }
    let bonus = if has_strong {
        (raw_pmi * 3.1).min(MAX_VO_SKIP_BONUS)
    } else if has_explicit {
        (raw_pmi * 1.95).min(MAX_VO_SKIP_GENERAL_BONUS)
    } else {
        raw_pmi.min(MAX_VO_SKIP_UNMARKED_BONUS)
    };
    (bonus, has_explicit)
}

/// Zero-binary-search, zero-heap-allocation evaluator for precomputed `(i, j, SeparableVoHit)`
/// pairs against a single candidate's flat character/term arrays (morphologically identical to
/// [`SpokenCollocationScorer::separable_vo_skip_bonus_and_anchors`]).
#[must_use]
pub fn evaluate_precomputed_vo_pairs(
    active_vo_pairs: &[(usize, usize, SeparableVoHit)],
    flat_chars: &[char],
    flat_term_ids: &[usize],
    term_syl_counts: &[usize],
) -> SeparableVoMatch {
    if active_vo_pairs.is_empty()
        || flat_chars.len() < 3
        || flat_chars.len() != flat_term_ids.len()
        || term_syl_counts.len() < 2
    {
        return SeparableVoMatch::default();
    }
    let char_total = flat_chars.len();
    let mut best = SeparableVoMatch::default();
    for &(i, j, hit) in active_vo_pairs {
        if j >= char_total || flat_chars[i] != hit.v_char || flat_chars[j] != hit.o_char {
            continue;
        }
        let v_tid = flat_term_ids[i];
        let o_tid = flat_term_ids[j];
        if o_tid <= v_tid {
            continue;
        }
        let v_len = term_syl_counts.get(v_tid).copied().unwrap_or(0);
        let v_at_start = i == 0 || flat_term_ids[i - 1] != v_tid;
        let v_valid = match v_len {
            1 => true,
            2..=4 => v_at_start && i + 1 < char_total && is_vo_v_follower(flat_chars[i + 1]),
            _ => false,
        };
        if !v_valid {
            continue;
        }
        let o_len = term_syl_counts.get(o_tid).copied().unwrap_or(0);
        let o_at_end = j + 1 == char_total || flat_term_ids[j + 1] != o_tid;
        let o_valid = match o_len {
            1 => true,
            2 => o_at_end,
            3..=4 => {
                o_at_end
                    && j + 1 >= o_len
                    && is_vo_o_prefix_morpheme(flat_chars[j + 1 - o_len])
            }
            _ => false,
        };
        if !o_valid {
            continue;
        }
        let (bonus, has_explicit_intervening) =
            score_vo_bonus(hit.pmi_nats, &flat_chars[i + 1..j]);
        let cand_match = SeparableVoMatch {
            bonus,
            v_char: hit.v_char,
            o_char: hit.o_char,
            v_syl_pos: i,
            o_syl_pos: j,
            v_is_single: v_len == 1,
            o_is_single: o_len == 1,
            has_explicit_intervening,
        };
        if cand_match.bonus > best.bonus
            || (cand_match.bonus == best.bonus
                && cand_match.single_anchor_count() > best.single_anchor_count())
        {
            best = cand_match;
        }
    }
    best
}

fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_i16_le(buf: &[u8], off: usize) -> i16 {
    i16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

fn slice_blob_str(blob: &[u8], off: u32, len: u16) -> io::Result<&str> {
    let start = usize::try_from(off).map_err(|_| invalid_data("CNIMESC1 blob offset overflow"))?;
    let end = start
        .checked_add(usize::from(len))
        .ok_or_else(|| invalid_data("CNIMESC1 blob end overflow"))?;
    let slice = blob
        .get(start..end)
        .ok_or_else(|| invalid_data("CNIMESC1 blob slice out of bounds"))?;
    std::str::from_utf8(slice).map_err(|_| invalid_data("CNIMESC1 invalid UTF-8 in string pool"))
}

impl SpokenCollocationsIndex {
    pub fn load_from_path(path: &Path) -> io::Result<Self> {
        let meta = fs::metadata(path)?;
        if meta.len() > MAX_FILE_BYTES as u64 {
            return Err(invalid_data(format!(
                "CNIMESC1 file too large: {} bytes",
                meta.len()
            )));
        }
        let bytes = fs::read(path)?;
        Self::from_bytes(bytes)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> io::Result<Self> {
        if bytes.len() < CNIMESC1_HEADER_BYTES {
            return Err(invalid_data("CNIMESC1 truncated header"));
        }
        if bytes.len() > MAX_FILE_BYTES {
            return Err(invalid_data("CNIMESC1 exceeds maximum size"));
        }
        if &bytes[0..8] != CNIMESC1_MAGIC {
            return Err(invalid_data("CNIMESC1 invalid magic"));
        }
        let version = read_u32_le(&bytes, 8);
        if version != CNIMESC1_VERSION {
            return Err(invalid_data(format!("CNIMESC1 unsupported version {version}")));
        }
        let flags = read_u32_le(&bytes, 12);
        if flags != 0 {
            return Err(invalid_data(format!("CNIMESC1 non-zero header flags {flags}")));
        }
        if bytes[40..64].iter().any(|&b| b != 0) {
            return Err(invalid_data("CNIMESC1 non-zero reserved header bytes"));
        }
        let syllable_count = read_u32_le(&bytes, 16) as usize;
        let phrase_record_count = read_u32_le(&bytes, 20) as usize;
        let vo_skip_record_count = read_u32_le(&bytes, 24) as usize;
        let blob_offset = read_u32_le(&bytes, 28) as usize;
        let blob_bytes = read_u32_le(&bytes, 32) as usize;
        let expected_crc = read_u32_le(&bytes, 36);

        if syllable_count > MAX_SYLLABLE_COUNT {
            return Err(invalid_data("CNIMESC1 syllable_count exceeds limit"));
        }
        if phrase_record_count > MAX_PHRASE_RECORD_COUNT {
            return Err(invalid_data("CNIMESC1 phrase_record_count exceeds limit"));
        }
        if vo_skip_record_count > MAX_VO_SKIP_RECORD_COUNT {
            return Err(invalid_data("CNIMESC1 vo_skip_record_count exceeds limit"));
        }

        let sec1_bytes = syllable_count
            .checked_mul(SYLLABLE_RECORD_BYTES)
            .ok_or_else(|| invalid_data("CNIMESC1 section 1 overflow"))?;
        let phrase_off = CNIMESC1_HEADER_BYTES
            .checked_add(sec1_bytes)
            .ok_or_else(|| invalid_data("CNIMESC1 phrase_off overflow"))?;
        let sec2_bytes = phrase_record_count
            .checked_mul(PHRASE_RECORD_BYTES)
            .ok_or_else(|| invalid_data("CNIMESC1 section 2 overflow"))?;
        let vo_off = phrase_off
            .checked_add(sec2_bytes)
            .ok_or_else(|| invalid_data("CNIMESC1 vo_off overflow"))?;
        let sec3_bytes = vo_skip_record_count
            .checked_mul(VO_SKIP_RECORD_BYTES)
            .ok_or_else(|| invalid_data("CNIMESC1 section 3 overflow"))?;
        let expected_blob_off = vo_off
            .checked_add(sec3_bytes)
            .ok_or_else(|| invalid_data("CNIMESC1 blob_offset overflow"))?;

        if blob_offset != expected_blob_off {
            return Err(invalid_data("CNIMESC1 blob_offset mismatch"));
        }
        if blob_offset
            .checked_add(blob_bytes)
            .is_none_or(|end| end != bytes.len())
        {
            return Err(invalid_data("CNIMESC1 file length mismatch"));
        }
        let actual_crc = crc32_ieee(&bytes[CNIMESC1_HEADER_BYTES..]);
        if actual_crc != expected_crc {
            return Err(invalid_data("CNIMESC1 payload CRC32 mismatch"));
        }

        let blob_slice = &bytes[blob_offset..];

        // Section 1: Self-contained syllable table (strictly ascending ASCII).
        let mut syllables = Vec::<Box<str>>::with_capacity(syllable_count);
        for i in 0..syllable_count {
            let rec_off = CNIMESC1_HEADER_BYTES + i * SYLLABLE_RECORD_BYTES;
            let off = read_u32_le(&bytes, rec_off);
            let len = read_u16_le(&bytes, rec_off + 4);
            let reserved = read_u16_le(&bytes, rec_off + 6);
            if reserved != 0 {
                return Err(invalid_data("CNIMESC1 non-zero SyllableRecord reserved"));
            }
            let syl = slice_blob_str(blob_slice, off, len)?;
            if !is_valid_ascii_syllable(syl) {
                return Err(invalid_data("CNIMESC1 invalid syllable token"));
            }
            if let Some(prev) = syllables.last()
                && prev.as_ref() >= syl
            {
                return Err(invalid_data("CNIMESC1 syllable table not strictly ascending"));
            }
            syllables.push(syl.into());
        }

        // Section 2: Reading-bound phrase table (strictly ascending by (hash, reading, surface)).
        let mut phrases = Vec::<StoredPhraseRecord>::with_capacity(phrase_record_count);
        let mut slang_exact = HashSet::<Box<str>>::new();
        let mut slang_substr_by_first = HashMap::<char, Vec<Box<str>>>::new();
        let mut prev_phrase_key: Option<(u64, &str, &str)> = None;

        for i in 0..phrase_record_count {
            let rec_off = phrase_off + i * PHRASE_RECORD_BYTES;
            let reading_hash = read_u64_le(&bytes, rec_off);
            let reading_off = read_u32_le(&bytes, rec_off + 8);
            let surface_off = read_u32_le(&bytes, rec_off + 12);
            let reading_len = read_u16_le(&bytes, rec_off + 16);
            let surface_len = read_u16_le(&bytes, rec_off + 18);
            let tier_raw = bytes[rec_off + 20];
            let rec_flags = bytes[rec_off + 21];
            let llr_q20 = bytes[rec_off + 22] as i8;
            let syl_count = bytes[rec_off + 23];

            if !(1..=64).contains(&reading_len) || !(3..=48).contains(&surface_len) {
                return Err(invalid_data("CNIMESC1 phrase field length out of range"));
            }
            let register_tier = RegisterTier::from_u8(tier_raw)
                .ok_or_else(|| invalid_data("CNIMESC1 invalid register_tier in phrase"))?;
            if (rec_flags & !PHRASE_ALLOWED_FLAGS_MASK) != 0 {
                return Err(invalid_data("CNIMESC1 unknown phrase flag bits"));
            }
            let allow_recall = (rec_flags & PHRASE_FLAG_ALLOW_STAGE1_RECALL) != 0;
            let substr_guard = (rec_flags & PHRASE_FLAG_SUBSTR_SLANG_GUARD) != 0;

            match register_tier {
                RegisterTier::Neutral | RegisterTier::ColloquialInformal => {
                    if !(2..=6).contains(&syl_count) {
                        return Err(invalid_data(
                            "CNIMESC1 Neutral/Colloquial syllable_count must be 2..=6",
                        ));
                    }
                    if substr_guard {
                        return Err(invalid_data(
                            "CNIMESC1 SUBSTR_SLANG_GUARD only permitted on Tier 2",
                        ));
                    }
                    if allow_recall && !(2..=5).contains(&syl_count) {
                        return Err(invalid_data(
                            "CNIMESC1 ALLOW_STAGE1_RECALL requires syllable_count 2..=5",
                        ));
                    }
                }
                RegisterTier::BluntEmotionalSlang => {
                    if !(1..=6).contains(&syl_count) {
                        return Err(invalid_data("CNIMESC1 Tier 2 syllable_count must be 1..=6"));
                    }
                    if llr_q20 != 0 {
                        return Err(invalid_data(
                            "CNIMESC1 Tier 2 BluntEmotionalSlang must have llr_q20 == 0",
                        ));
                    }
                    if allow_recall {
                        return Err(invalid_data(
                            "CNIMESC1 Tier 2 BluntEmotionalSlang must not set ALLOW_STAGE1_RECALL",
                        ));
                    }
                    if substr_guard && syl_count < 2 {
                        return Err(invalid_data(
                            "CNIMESC1 SUBSTR_SLANG_GUARD requires syllable_count >= 2",
                        ));
                    }
                }
            }

            let reading = slice_blob_str(blob_slice, reading_off, reading_len)?;
            let surface = slice_blob_str(blob_slice, surface_off, surface_len)?;

            if fnv1a64(reading.as_bytes()) != reading_hash {
                return Err(invalid_data("CNIMESC1 reading_hash mismatch"));
            }
            let expected_syls = usize::from(syl_count);
            let mut actual_syls = 0_usize;
            for tok in reading.split(' ') {
                if !is_valid_ascii_syllable(tok) {
                    return Err(invalid_data("CNIMESC1 invalid syllable inside reading"));
                }
                actual_syls += 1;
            }
            if actual_syls != expected_syls {
                return Err(invalid_data("CNIMESC1 reading syllable count mismatch"));
            }
            let mut char_count = 0_usize;
            for ch in surface.chars() {
                if !is_cjk_han(ch) {
                    return Err(invalid_data("CNIMESC1 non-CJK character in surface"));
                }
                char_count += 1;
            }
            if char_count != expected_syls {
                return Err(invalid_data("CNIMESC1 surface char count != syllable_count"));
            }

            let key = (reading_hash, reading, surface);
            if let Some(prev) = prev_phrase_key
                && prev >= key
            {
                return Err(invalid_data(
                    "CNIMESC1 PhoneticPhraseRecord table not strictly ascending",
                ));
            }
            prev_phrase_key = Some(key);

            if register_tier == RegisterTier::BluntEmotionalSlang {
                slang_exact.insert(surface.into());
                if substr_guard && let Some(first_ch) = surface.chars().next() {
                    let bucket = slang_substr_by_first.entry(first_ch).or_default();
                    if !bucket.iter().any(|existing| existing.as_ref() == surface) {
                        bucket.push(surface.into());
                    }
                }
            }

            phrases.push(StoredPhraseRecord {
                reading_hash,
                reading_off,
                surface_off,
                reading_len,
                surface_len,
                register_tier,
                flags: rec_flags,
                llr_q20,
                _syllable_count: syl_count,
            });
        }

        // Section 3: Separable V...O skip table (strictly ascending by (v_syl, o_syl, v_cp, o_cp)).
        let mut vo_skips = Vec::<StoredVoSkipRecord>::with_capacity(vo_skip_record_count);
        let mut prev_vo_key: Option<(u16, u16, u32, u32)> = None;
        for i in 0..vo_skip_record_count {
            let rec_off = vo_off + i * VO_SKIP_RECORD_BYTES;
            let v_cp = read_u32_le(&bytes, rec_off);
            let o_cp = read_u32_le(&bytes, rec_off + 4);
            let v_syl = read_u16_le(&bytes, rec_off + 8);
            let o_syl = read_u16_le(&bytes, rec_off + 10);
            let max_gap_syls = bytes[rec_off + 12];
            let tier_raw = bytes[rec_off + 13];
            let pmi_centinats = read_i16_le(&bytes, rec_off + 14);

            let v_char = char::from_u32(v_cp)
                .filter(|&c| is_cjk_han(c))
                .ok_or_else(|| invalid_data("CNIMESC1 invalid v_cp"))?;
            let o_char = char::from_u32(o_cp)
                .filter(|&c| is_cjk_han(c))
                .ok_or_else(|| invalid_data("CNIMESC1 invalid o_cp"))?;
            if usize::from(v_syl) >= syllable_count || usize::from(o_syl) >= syllable_count {
                return Err(invalid_data("CNIMESC1 V...O syllable index out of bounds"));
            }
            if !(1..=6).contains(&max_gap_syls) {
                return Err(invalid_data("CNIMESC1 max_gap_syls must be 1..=6"));
            }
            let register_tier = RegisterTier::from_u8(tier_raw)
                .ok_or_else(|| invalid_data("CNIMESC1 invalid register_tier in V...O"))?;
            if register_tier == RegisterTier::BluntEmotionalSlang && pmi_centinats != 0 {
                return Err(invalid_data(
                    "CNIMESC1 Tier 2 V...O must have pmi_centinats == 0",
                ));
            }
            let vo_key = (v_syl, o_syl, v_cp, o_cp);
            if let Some(prev) = prev_vo_key
                && prev >= vo_key
            {
                return Err(invalid_data(
                    "CNIMESC1 SeparableVoSkipRecord table not strictly ascending",
                ));
            }
            prev_vo_key = Some(vo_key);
            vo_skips.push(StoredVoSkipRecord {
                v_char,
                o_char,
                v_syl,
                o_syl,
                max_gap_syls,
                register_tier,
                pmi_centinats,
            });
        }

        let mut syl_to_id = HashMap::<Box<str>, u16>::with_capacity(syllables.len());
        for (idx, s) in syllables.iter().enumerate() {
            if let Ok(id) = u16::try_from(idx) {
                syl_to_id.insert(s.clone(), id);
            }
        }
        let mut phrase_ranges_by_hash = HashMap::<u64, (u32, u32)>::with_capacity(phrases.len());
        let mut p_idx = 0_usize;
        while p_idx < phrases.len() {
            let h = phrases[p_idx].reading_hash;
            let start = p_idx;
            while p_idx < phrases.len() && phrases[p_idx].reading_hash == h {
                p_idx += 1;
            }
            phrase_ranges_by_hash.insert(h, (start as u32, p_idx as u32));
        }
        let mut vo_v_present = vec![false; syllables.len()];
        let mut vo_ranges_by_pair = HashMap::<u32, (u32, u32)>::with_capacity(vo_skips.len());
        let mut v_idx = 0_usize;
        while v_idx < vo_skips.len() {
            let v_syl = vo_skips[v_idx].v_syl;
            let o_syl = vo_skips[v_idx].o_syl;
            let start = v_idx;
            let mut has_non_slang = false;
            while v_idx < vo_skips.len()
                && vo_skips[v_idx].v_syl == v_syl
                && vo_skips[v_idx].o_syl == o_syl
            {
                if vo_skips[v_idx].register_tier != RegisterTier::BluntEmotionalSlang {
                    has_non_slang = true;
                }
                v_idx += 1;
            }
            if has_non_slang {
                vo_v_present[usize::from(v_syl)] = true;
                let pair_key = (u32::from(v_syl) << 16) | u32::from(o_syl);
                vo_ranges_by_pair.insert(pair_key, (start as u32, v_idx as u32));
            }
        }

        let blob = blob_slice.to_vec();
        Ok(Self {
            syllables,
            syl_to_id,
            phrases,
            phrase_ranges_by_hash,
            vo_skips,
            vo_v_present,
            vo_ranges_by_pair,
            blob,
            slang_exact,
            slang_substr_by_first,
        })
    }

    /// Encodes source records into a canonical `CNIMESC1` v1 binary payload.
    pub fn encode_from_records(
        phrases: &[SpokenPhraseSourceRecord],
        vo_skips: &[SeparableVoSourceRecord],
    ) -> io::Result<Vec<u8>> {
        let mut syl_set = std::collections::BTreeSet::<String>::new();
        for p in phrases {
            for tok in p.reading.split(' ') {
                if !is_valid_ascii_syllable(tok) {
                    return Err(invalid_data(format!("invalid syllable in phrase: {tok}")));
                }
                syl_set.insert(tok.to_owned());
            }
        }
        for v in vo_skips {
            if !is_valid_ascii_syllable(&v.v_syl) || !is_valid_ascii_syllable(&v.o_syl) {
                return Err(invalid_data("invalid syllable in V...O record"));
            }
            syl_set.insert(v.v_syl.clone());
            syl_set.insert(v.o_syl.clone());
        }
        let syllables: Vec<String> = syl_set.into_iter().collect();
        let syl_id_map: HashMap<&str, u16> = syllables
            .iter()
            .enumerate()
            .map(|(i, s)| (s.as_str(), i as u16))
            .collect();

        // Build deduplicated UTF-8 string pool.
        let mut blob = Vec::<u8>::new();
        let mut intern_map = BTreeMap::<String, (u32, u16)>::new();
        let mut intern = |s: &str| -> io::Result<(u32, u16)> {
            if let Some(&entry) = intern_map.get(s) {
                return Ok(entry);
            }
            let off = u32::try_from(blob.len())
                .map_err(|_| invalid_data("CNIMESC1 blob offset overflow"))?;
            let len =
                u16::try_from(s.len()).map_err(|_| invalid_data("CNIMESC1 string too long"))?;
            blob.extend_from_slice(s.as_bytes());
            intern_map.insert(s.to_owned(), (off, len));
            Ok((off, len))
        };

        let mut syl_records = Vec::with_capacity(syllables.len());
        for syl in &syllables {
            let (off, len) = intern(syl)?;
            syl_records.push((off, len));
        }

        let mut sorted_phrases: Vec<(u64, &SpokenPhraseSourceRecord)> = phrases
            .iter()
            .map(|p| (fnv1a64(p.reading.as_bytes()), p))
            .collect();
        sorted_phrases.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.reading.as_bytes().cmp(b.1.reading.as_bytes()))
                .then_with(|| a.1.surface.as_bytes().cmp(b.1.surface.as_bytes()))
        });
        sorted_phrases
            .dedup_by(|a, b| a.0 == b.0 && a.1.reading == b.1.reading && a.1.surface == b.1.surface);

        let mut phrase_entries = Vec::with_capacity(sorted_phrases.len());
        for (hash, p) in &sorted_phrases {
            let (r_off, r_len) = intern(&p.reading)?;
            let (s_off, s_len) = intern(&p.surface)?;
            let syl_count = u8::try_from(p.surface.chars().count())
                .map_err(|_| invalid_data("surface char count overflow"))?;
            phrase_entries.push((*hash, r_off, s_off, r_len, s_len, p.register_tier, p.flags, p.llr_q20, syl_count));
        }

        let mut sorted_vo: Vec<(u16, u16, u32, u32, u8, RegisterTier, i16)> = vo_skips
            .iter()
            .map(|v| {
                let v_syl = *syl_id_map
                    .get(v.v_syl.as_str())
                    .expect("v_syl interned");
                let o_syl = *syl_id_map
                    .get(v.o_syl.as_str())
                    .expect("o_syl interned");
                (
                    v_syl,
                    o_syl,
                    v.v_char as u32,
                    v.o_char as u32,
                    v.max_gap_syls,
                    v.register_tier,
                    v.pmi_centinats,
                )
            })
            .collect();
        sorted_vo.sort_by_key(|r| (r.0, r.1, r.2, r.3));
        sorted_vo.dedup_by_key(|r| (r.0, r.1, r.2, r.3));

        let mut payload = Vec::<u8>::with_capacity(
            syl_records.len() * SYLLABLE_RECORD_BYTES
                + phrase_entries.len() * PHRASE_RECORD_BYTES
                + sorted_vo.len() * VO_SKIP_RECORD_BYTES
                + blob.len(),
        );
        for &(off, len) in &syl_records {
            payload.extend_from_slice(&off.to_le_bytes());
            payload.extend_from_slice(&len.to_le_bytes());
            payload.extend_from_slice(&0_u16.to_le_bytes());
        }
        for &(hash, r_off, s_off, r_len, s_len, tier, flags, llr_q20, syl_count) in &phrase_entries {
            payload.extend_from_slice(&hash.to_le_bytes());
            payload.extend_from_slice(&r_off.to_le_bytes());
            payload.extend_from_slice(&s_off.to_le_bytes());
            payload.extend_from_slice(&r_len.to_le_bytes());
            payload.extend_from_slice(&s_len.to_le_bytes());
            payload.push(tier as u8);
            payload.push(flags);
            payload.push(llr_q20 as u8);
            payload.push(syl_count);
        }
        for &(v_syl, o_syl, v_cp, o_cp, max_gap, tier, pmi) in &sorted_vo {
            payload.extend_from_slice(&v_cp.to_le_bytes());
            payload.extend_from_slice(&o_cp.to_le_bytes());
            payload.extend_from_slice(&v_syl.to_le_bytes());
            payload.extend_from_slice(&o_syl.to_le_bytes());
            payload.push(max_gap);
            payload.push(tier as u8);
            payload.extend_from_slice(&pmi.to_le_bytes());
        }
        let blob_offset = CNIMESC1_HEADER_BYTES + payload.len();
        payload.extend_from_slice(&blob);

        let crc = crc32_ieee(&payload);
        let mut out = Vec::<u8>::with_capacity(CNIMESC1_HEADER_BYTES + payload.len());
        out.extend_from_slice(CNIMESC1_MAGIC);
        out.extend_from_slice(&CNIMESC1_VERSION.to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&(syl_records.len() as u32).to_le_bytes());
        out.extend_from_slice(&(phrase_entries.len() as u32).to_le_bytes());
        out.extend_from_slice(&(sorted_vo.len() as u32).to_le_bytes());
        out.extend_from_slice(&(blob_offset as u32).to_le_bytes());
        out.extend_from_slice(&(blob.len() as u32).to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&[0_u8; 24]);
        debug_assert_eq!(out.len(), CNIMESC1_HEADER_BYTES);
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// Builds a validated `SpokenCollocationsIndex` directly from synthetic records (for tests).
    pub fn from_synthetic_records(
        phrases: &[SpokenPhraseSourceRecord],
        vo_skips: &[SeparableVoSourceRecord],
    ) -> io::Result<Self> {
        let bytes = Self::encode_from_records(phrases, vo_skips)?;
        Self::from_bytes(bytes)
    }

    #[must_use]
    pub fn syllable_count(&self) -> usize {
        self.syllables.len()
    }

    #[must_use]
    pub fn phrase_count(&self) -> usize {
        self.phrases.len()
    }

    #[must_use]
    pub fn vo_skip_count(&self) -> usize {
        self.vo_skips.len()
    }

    #[must_use]
    fn blob_str(&self, off: u32, len: u16) -> &str {
        let start = off as usize;
        let end = start + usize::from(len);
        // Validated at load time in `from_bytes`.
        std::str::from_utf8(&self.blob[start..end]).unwrap_or("")
    }

    #[must_use]
    fn syllable_id(&self, syl: &str) -> Option<u16> {
        self.syl_to_id.get(syl).copied()
    }

    fn phrase_range_for_reading(&self, reading_space_sep: &str) -> std::ops::Range<usize> {
        let hash = fnv1a64(reading_space_sep.as_bytes());
        let Some(&(h_start, h_end)) = self.phrase_ranges_by_hash.get(&hash) else {
            return 0..0;
        };
        let mut start = h_start as usize;
        let end_limit = h_end as usize;
        while start < end_limit {
            let r = &self.phrases[start];
            if self.blob_str(r.reading_off, r.reading_len) == reading_space_sep {
                break;
            }
            start += 1;
        }
        let mut end = start;
        while end < end_limit {
            let r = &self.phrases[end];
            if self.blob_str(r.reading_off, r.reading_len) != reading_space_sep {
                break;
            }
            end += 1;
        }
        start..end
    }

    #[must_use]
    fn phrase_hit_from(&self, rec: &StoredPhraseRecord) -> SpokenPhraseHit<'_> {
        let llr_nats = if rec.register_tier == RegisterTier::BluntEmotionalSlang {
            0.0
        } else {
            f32::from(rec.llr_q20) * 0.05
        };
        let allow_stage1_recall = rec.register_tier != RegisterTier::BluntEmotionalSlang
            && (rec.flags & PHRASE_FLAG_ALLOW_STAGE1_RECALL) != 0;
        SpokenPhraseHit {
            reading: self.blob_str(rec.reading_off, rec.reading_len),
            surface: self.blob_str(rec.surface_off, rec.surface_len),
            register_tier: rec.register_tier,
            llr_nats,
            allow_stage1_recall,
        }
    }
}

impl SpokenCollocationScorer for SpokenCollocationsIndex {
    fn has_reading(&self, reading_space_sep: &str) -> bool {
        let range = self.phrase_range_for_reading(reading_space_sep);
        self.phrases[range]
            .iter()
            .any(|r| r.register_tier != RegisterTier::BluntEmotionalSlang && r.llr_q20 > 0)
    }

    fn has_any_vo_pair(&self, syls: &[&str]) -> bool {
        if self.vo_ranges_by_pair.is_empty() || syls.len() < 3 {
            return false;
        }
        let n = syls.len();
        let mut stack_ids = [u16::MAX; 32];
        let mut heap_ids;
        let ids: &mut [u16] = if n <= stack_ids.len() {
            &mut stack_ids[..n]
        } else {
            heap_ids = vec![u16::MAX; n];
            &mut heap_ids
        };
        for (dst, &s) in ids.iter_mut().zip(syls) {
            if let Some(id) = self.syllable_id(s) {
                *dst = id;
            }
        }
        for i in 0..n.saturating_sub(2) {
            let v_id = ids[i];
            if v_id == u16::MAX || !self.vo_v_present[usize::from(v_id)] {
                continue;
            }
            let max_j = (i + 7).min(n - 1);
            for j in (i + 2)..=max_j {
                let o_id = ids[j];
                if o_id == u16::MAX {
                    continue;
                }
                let pair_key = (u32::from(v_id) << 16) | u32::from(o_id);
                let Some(&(start, end)) = self.vo_ranges_by_pair.get(&pair_key) else {
                    continue;
                };
                let gap = j - i - 1;
                for rec in &self.vo_skips[start as usize..end as usize] {
                    if rec.register_tier != RegisterTier::BluntEmotionalSlang
                        && gap <= usize::from(rec.max_gap_syls)
                        && rec.pmi_centinats > 0
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn collect_vo_pairs_for_syls(
        &self,
        syls: &[&str],
        out: &mut Vec<(usize, usize, SeparableVoHit)>,
    ) {
        out.clear();
        if self.vo_ranges_by_pair.is_empty() || syls.len() < 3 {
            return;
        }
        let n = syls.len();
        let mut stack_ids = [u16::MAX; 32];
        let mut heap_ids;
        let ids: &mut [u16] = if n <= stack_ids.len() {
            &mut stack_ids[..n]
        } else {
            heap_ids = vec![u16::MAX; n];
            &mut heap_ids
        };
        for (dst, &s) in ids.iter_mut().zip(syls) {
            if let Some(id) = self.syllable_id(s) {
                *dst = id;
            }
        }
        for i in 0..n.saturating_sub(2) {
            let v_id = ids[i];
            if v_id == u16::MAX || !self.vo_v_present[usize::from(v_id)] {
                continue;
            }
            let max_j = (i + 7).min(n - 1);
            for j in (i + 2)..=max_j {
                let o_id = ids[j];
                if o_id == u16::MAX {
                    continue;
                }
                let pair_key = (u32::from(v_id) << 16) | u32::from(o_id);
                let Some(&(start, end)) = self.vo_ranges_by_pair.get(&pair_key) else {
                    continue;
                };
                let gap = j - i - 1;
                for rec in &self.vo_skips[start as usize..end as usize] {
                    if rec.register_tier != RegisterTier::BluntEmotionalSlang
                        && gap <= usize::from(rec.max_gap_syls)
                        && rec.pmi_centinats > 0
                    {
                        out.push((
                            i,
                            j,
                            SeparableVoHit {
                                v_char: rec.v_char,
                                o_char: rec.o_char,
                                max_gap_syls: rec.max_gap_syls,
                                register_tier: rec.register_tier,
                                pmi_nats: f32::from(rec.pmi_centinats) * 0.01,
                            },
                        ));
                    }
                }
            }
        }
    }

    fn phrase_llr_bonus(&self, reading_space_sep: &str, surface: &str) -> (f32, RegisterTier) {
        match self.phrase_record(reading_space_sep, surface) {
            Some(hit) => (hit.llr_nats, hit.register_tier),
            None => (0.0, RegisterTier::Neutral),
        }
    }

    fn phrase_record(&self, reading_space_sep: &str, surface: &str) -> Option<SpokenPhraseHit<'_>> {
        let range = self.phrase_range_for_reading(reading_space_sep);
        self.phrases[range]
            .iter()
            .find(|r| self.blob_str(r.surface_off, r.surface_len) == surface)
            .map(|r| self.phrase_hit_from(r))
    }

    fn lookup_recall_phrases<'a>(
        &'a self,
        reading_space_sep: &str,
        out: &mut Vec<SpokenPhraseHit<'a>>,
    ) {
        out.clear();
        let range = self.phrase_range_for_reading(reading_space_sep);
        for rec in &self.phrases[range] {
            if rec.register_tier != RegisterTier::BluntEmotionalSlang
                && (rec.flags & PHRASE_FLAG_ALLOW_STAGE1_RECALL) != 0
            {
                out.push(self.phrase_hit_from(rec));
            }
        }
        out.sort_by(|a, b| {
            b.llr_nats
                .total_cmp(&a.llr_nats)
                .then_with(|| a.surface.cmp(b.surface))
        });
    }

    fn lookup_vo_skip_pairs(&self, v_syl: &str, o_syl: &str, out: &mut Vec<SeparableVoHit>) {
        out.clear();
        let (Some(v_id), Some(o_id)) = (self.syllable_id(v_syl), self.syllable_id(o_syl)) else {
            return;
        };
        let pair_key = (u32::from(v_id) << 16) | u32::from(o_id);
        let Some(&(start, end)) = self.vo_ranges_by_pair.get(&pair_key) else {
            return;
        };
        for rec in &self.vo_skips[start as usize..end as usize] {
            if rec.register_tier == RegisterTier::BluntEmotionalSlang {
                continue;
            }
            out.push(SeparableVoHit {
                v_char: rec.v_char,
                o_char: rec.o_char,
                max_gap_syls: rec.max_gap_syls,
                register_tier: rec.register_tier,
                pmi_nats: f32::from(rec.pmi_centinats) * 0.01,
            });
        }
    }

    fn separable_vo_skip_bonus(&self, terms: &[String], term_pinyin: &[String]) -> f32 {
        self.separable_vo_skip_bonus_and_anchors(terms, term_pinyin)
            .bonus
    }

    fn separable_vo_skip_bonus_and_anchors(
        &self,
        terms: &[String],
        term_pinyin: &[String],
    ) -> SeparableVoMatch {
        const STACK_CAP: usize = 32;
        if self.vo_skips.is_empty() || terms.len() < 2 || terms.len() != term_pinyin.len() {
            return SeparableVoMatch::default();
        }
        // Zero-heap-allocation stack anchor buffers (`<= 32` chars covers all IME paths).
        // Tuple: `(term_idx, syl_pos, anchor_char, syl_id, is_single_char_term)`.
        let mut v_anchors = [(0_usize, 0_usize, '\0', 0_u16, false); STACK_CAP];
        let mut v_len = 0_usize;
        let mut o_anchors = [(0_usize, 0_usize, '\0', 0_u16, false); STACK_CAP];
        let mut o_len = 0_usize;
        let mut flat_chars = ['\0'; STACK_CAP];
        let mut char_total = 0_usize;
        let mut syl_offset = 0_usize;

        for (term_idx, (term, reading)) in terms.iter().zip(term_pinyin).enumerate() {
            let mut syl_iter = reading.split_ascii_whitespace();
            let s0 = syl_iter.next();
            let mut last_syl = s0;
            let mut syl_count = usize::from(s0.is_some());
            for s in syl_iter {
                last_syl = Some(s);
                syl_count += 1;
            }
            let char_start = char_total;
            let mut char_count = 0_usize;
            for ch in term.chars() {
                if char_total < STACK_CAP {
                    flat_chars[char_total] = ch;
                    char_total += 1;
                }
                char_count += 1;
            }
            if char_start + char_count > STACK_CAP {
                break;
            }
            let c0 = (char_count >= 1).then(|| flat_chars[char_start]);
            let c1 = (char_count >= 2).then(|| flat_chars[char_start + 1]);
            let last_ch = (char_count >= 1).then(|| flat_chars[char_start + char_count - 1]);
            if char_count == syl_count {
                match (c0, c1, last_ch, syl_count) {
                    (Some(ch0), None, _, 1) => {
                        if let Some(syl_id) = s0.and_then(|s| self.syllable_id(s)) {
                            if v_len < STACK_CAP {
                                v_anchors[v_len] = (term_idx, syl_offset, ch0, syl_id, true);
                                v_len += 1;
                            }
                            if o_len < STACK_CAP {
                                o_anchors[o_len] = (term_idx, syl_offset, ch0, syl_id, true);
                                o_len += 1;
                            }
                        }
                    }
                    (Some(ch0), Some(ch1), _, 2) => {
                        if is_vo_v_follower(ch1)
                            && v_len < STACK_CAP
                            && let Some(syl_id) = s0.and_then(|s| self.syllable_id(s))
                        {
                            v_anchors[v_len] = (term_idx, syl_offset, ch0, syl_id, false);
                            v_len += 1;
                        }
                        if o_len < STACK_CAP
                            && let Some(syl_id) = last_syl.and_then(|s| self.syllable_id(s))
                        {
                            o_anchors[o_len] = (term_idx, syl_offset + 1, ch1, syl_id, false);
                            o_len += 1;
                        }
                    }
                    (Some(ch0), Some(ch1), Some(ch_last), 3..=4) => {
                        if is_vo_v_follower(ch1)
                            && v_len < STACK_CAP
                            && let Some(syl_id) = s0.and_then(|s| self.syllable_id(s))
                        {
                            v_anchors[v_len] = (term_idx, syl_offset, ch0, syl_id, false);
                            v_len += 1;
                        }
                        if is_vo_o_prefix_morpheme(ch0)
                            && o_len < STACK_CAP
                            && let Some(syl_id) = last_syl.and_then(|s| self.syllable_id(s))
                        {
                            o_anchors[o_len] = (
                                term_idx,
                                syl_offset + syl_count - 1,
                                ch_last,
                                syl_id,
                                false,
                            );
                            o_len += 1;
                        }
                    }
                    _ => {}
                }
            }
            syl_offset += syl_count;
        }

        if v_len == 0 || o_len == 0 {
            return SeparableVoMatch::default();
        }

        let mut best = SeparableVoMatch::default();
        for &(v_term_idx, v_syl_pos, v_ch, v_id, v_is_single) in &v_anchors[..v_len] {
            for &(o_term_idx, o_syl_pos, o_ch, o_id, o_is_single) in &o_anchors[..o_len] {
                if o_term_idx <= v_term_idx || o_syl_pos <= v_syl_pos + 1 {
                    continue;
                }
                let gap = o_syl_pos - v_syl_pos - 1;
                if gap > 6 {
                    break;
                }
                let pair_key = (u32::from(v_id) << 16) | u32::from(o_id);
                let Some(&(start, end)) = self.vo_ranges_by_pair.get(&pair_key) else {
                    continue;
                };
                if let Some(rec) = self.vo_skips[start as usize..end as usize]
                    .iter()
                    .find(|r| r.v_char == v_ch && r.o_char == o_ch)
                {
                    if rec.register_tier != RegisterTier::BluntEmotionalSlang
                        && gap <= usize::from(rec.max_gap_syls)
                        && rec.pmi_centinats > 0
                    {
                        let raw_pmi = f32::from(rec.pmi_centinats) * 0.01;
                        let mid = flat_chars
                            .get(v_syl_pos + 1..o_syl_pos.min(char_total))
                            .unwrap_or(&[]);
                        let (bonus, has_explicit_intervening) = score_vo_bonus(raw_pmi, mid);
                        let cand_match = SeparableVoMatch {
                            bonus,
                            v_char: v_ch,
                            o_char: o_ch,
                            v_syl_pos,
                            o_syl_pos,
                            v_is_single,
                            o_is_single,
                            has_explicit_intervening,
                        };
                        if cand_match.bonus > best.bonus
                            || (cand_match.bonus == best.bonus
                                && cand_match.single_anchor_count() > best.single_anchor_count())
                        {
                            best = cand_match;
                        }
                    }
                }
            }
        }
        best
    }

    fn is_blunt_emotional_slang_blocked(&self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        if self.slang_exact.contains(text) {
            return true;
        }
        if self.slang_substr_by_first.is_empty() {
            return false;
        }
        for (byte_idx, ch) in text.char_indices() {
            if let Some(bucket) = self.slang_substr_by_first.get(&ch) {
                let tail = &text[byte_idx..];
                if bucket.iter().any(|slang| tail.starts_with(slang.as_ref())) {
                    return true;
                }
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_records() -> (Vec<SpokenPhraseSourceRecord>, Vec<SeparableVoSourceRecord>) {
        let phrases = vec![
            SpokenPhraseSourceRecord {
                reading: "shuai guo".into(),
                surface: "甩锅".into(),
                register_tier: RegisterTier::ColloquialInformal,
                flags: PHRASE_FLAG_ALLOW_STAGE1_RECALL,
                llr_q20: 36, // +1.80 nats
            },
            SpokenPhraseSourceRecord {
                reading: "hua bing".into(),
                surface: "画饼".into(),
                register_tier: RegisterTier::ColloquialInformal,
                flags: PHRASE_FLAG_ALLOW_STAGE1_RECALL,
                llr_q20: 30, // +1.50 nats
            },
            SpokenPhraseSourceRecord {
                reading: "cao dan".into(),
                surface: "操蛋".into(),
                register_tier: RegisterTier::BluntEmotionalSlang,
                flags: PHRASE_FLAG_SUBSTR_SLANG_GUARD,
                llr_q20: 0,
            },
            SpokenPhraseSourceRecord {
                reading: "gun".into(),
                surface: "滚".into(),
                register_tier: RegisterTier::BluntEmotionalSlang,
                flags: 0,
                llr_q20: 0,
            },
        ];
        let vo_skips = vec![
            SeparableVoSourceRecord {
                v_char: '帮',
                o_char: '忙',
                v_syl: "bang".into(),
                o_syl: "mang".into(),
                max_gap_syls: 4,
                register_tier: RegisterTier::Neutral,
                pmi_centinats: 150, // +1.50 nats
            },
            SeparableVoSourceRecord {
                v_char: '请',
                o_char: '假',
                v_syl: "qing".into(),
                o_syl: "jia".into(),
                max_gap_syls: 3,
                register_tier: RegisterTier::Neutral,
                pmi_centinats: 220, // clamped to 1.80
            },
            SeparableVoSourceRecord {
                v_char: '操',
                o_char: '蛋',
                v_syl: "cao".into(),
                o_syl: "dan".into(),
                max_gap_syls: 2,
                register_tier: RegisterTier::BluntEmotionalSlang,
                pmi_centinats: 0,
            },
        ];
        (phrases, vo_skips)
    }

    #[test]
    fn roundtrip_valid_cnimesc1_and_verify_scoring_recall_vo_and_slang() {
        let (phrases, vo_skips) = sample_records();
        let bytes = SpokenCollocationsIndex::encode_from_records(&phrases, &vo_skips).unwrap();
        let idx = SpokenCollocationsIndex::from_bytes(bytes).unwrap();
        assert_eq!(idx.phrase_count(), 4);
        assert_eq!(idx.vo_skip_count(), 3);

        // Phonetic-bound LLR lookup.
        let (llr, tier) = idx.phrase_llr_bonus("shuai guo", "甩锅");
        assert!((llr - 1.80).abs() < 1e-5);
        assert_eq!(tier, RegisterTier::ColloquialInformal);
        // Same surface under wrong reading must NOT hit.
        assert_eq!(idx.phrase_llr_bonus("shui guo", "甩锅"), (0.0, RegisterTier::Neutral));
        // Tier 2 always gives 0.0 bonus and never returns from recall lookup.
        assert_eq!(
            idx.phrase_llr_bonus("cao dan", "操蛋"),
            (0.0, RegisterTier::BluntEmotionalSlang)
        );
        let mut recall = Vec::new();
        idx.lookup_recall_phrases("shuai guo", &mut recall);
        assert_eq!(recall.len(), 1);
        assert_eq!(recall[0].surface, "甩锅");
        idx.lookup_recall_phrases("cao dan", &mut recall);
        assert!(recall.is_empty());

        // V...O skip 3-tier morphology & caps:
        // - general classifier/demonstrative intervening (`帮我个大忙`): 1.95x <= 3.4
        // - strong verbal aspect/complement/negation/interrogative (`帮了我忙`): 3.1x <= 5.2
        // - unmarked intervening (`请明天假`): <= 1.8
        let bonus = idx.separable_vo_skip_bonus(
            &["帮".into(), "我".into(), "个".into(), "大忙".into()],
            &["bang".into(), "wo".into(), "ge".into(), "da mang".into()],
        );
        assert!((bonus - 1.50 * 1.95).abs() < 1e-5);
        // Strong aspect complement on V (`帮了...忙`) scales at 3.1x (<= 5.2).
        let bonus_aspect = idx.separable_vo_skip_bonus(
            &["帮了".into(), "我".into(), "忙".into()],
            &["bang le".into(), "wo".into(), "mang".into()],
        );
        assert!((bonus_aspect - 1.50 * 3.1).abs() < 1e-5);
        // Unrelated compound noun (`帮派...忙`) rejected by morphology guard.
        let bonus_compound = idx.separable_vo_skip_bonus(
            &["帮派".into(), "很".into(), "忙".into()],
            &["bang pai".into(), "hen".into(), "mang".into()],
        );
        assert_eq!(bonus_compound, 0.0);
        // General classifier cap at 3.40 (`请个长假`), strong verbal cap at 5.20 (`请不了假`),
        // and unmarked cap strictly at 1.80 (`请明天假`).
        let bonus_general_cap = idx.separable_vo_skip_bonus(
            &["请".into(), "个".into(), "长假".into()],
            &["qing".into(), "ge".into(), "chang jia".into()],
        );
        assert!((bonus_general_cap - MAX_VO_SKIP_GENERAL_BONUS).abs() < 1e-5);
        let bonus_strong_cap = idx.separable_vo_skip_bonus(
            &["请".into(), "不了".into(), "假".into()],
            &["qing".into(), "bu liao".into(), "jia".into()],
        );
        assert!((bonus_strong_cap - MAX_VO_SKIP_BONUS).abs() < 1e-5);
        let bonus_unmarked = idx.separable_vo_skip_bonus(
            &["请".into(), "明天".into(), "假".into()],
            &["qing".into(), "ming tian".into(), "jia".into()],
        );
        assert!((bonus_unmarked - MAX_VO_SKIP_UNMARKED_BONUS).abs() < 1e-5);
        // Tier 2 V...O filtered out of lookup & scoring.
        let mut vo_hits = Vec::new();
        idx.lookup_vo_skip_pairs("cao", "dan", &mut vo_hits);
        assert!(vo_hits.is_empty());

        // L4 exact + SUBSTR_SLANG_GUARD matching (and no false positive on non-substr 1-char word).
        assert!(idx.is_blunt_emotional_slang_blocked("操蛋"));
        assert!(idx.is_blunt_emotional_slang_blocked("真是操蛋啊"));
        assert!(idx.is_blunt_emotional_slang_blocked("滚"));
        assert!(!idx.is_blunt_emotional_slang_blocked("滚动条"));
        assert!(!idx.is_blunt_emotional_slang_blocked("甩锅"));
    }

    #[test]
    fn rejects_corrupt_truncated_bad_crc_and_tier2_poisoned_binaries() {
        let (phrases, vo_skips) = sample_records();
        let valid = SpokenCollocationsIndex::encode_from_records(&phrases, &vo_skips).unwrap();

        // Bad magic
        let mut bad_magic = valid.clone();
        bad_magic[0] = b'X';
        assert!(SpokenCollocationsIndex::from_bytes(bad_magic).is_err());

        // Unsupported version
        let mut bad_ver = valid.clone();
        bad_ver[8..12].copy_from_slice(&2_u32.to_le_bytes());
        assert!(SpokenCollocationsIndex::from_bytes(bad_ver).is_err());

        // Non-zero reserved byte
        let mut bad_res = valid.clone();
        bad_res[45] = 1;
        assert!(SpokenCollocationsIndex::from_bytes(bad_res).is_err());

        // Truncated file
        assert!(SpokenCollocationsIndex::from_bytes(valid[..valid.len() - 1].to_vec()).is_err());
        assert!(SpokenCollocationsIndex::from_bytes(valid[..32].to_vec()).is_err());

        // Corrupted CRC32
        let mut bad_crc = valid.clone();
        let last = bad_crc.len() - 1;
        bad_crc[last] ^= 0xFF;
        assert!(SpokenCollocationsIndex::from_bytes(bad_crc).is_err());

        // Tier 2 with non-zero llr_q20 rejected even with valid CRC.
        let poisoned_llr = vec![SpokenPhraseSourceRecord {
            reading: "cao dan".into(),
            surface: "操蛋".into(),
            register_tier: RegisterTier::BluntEmotionalSlang,
            flags: 0,
            llr_q20: 10,
        }];
        let bytes = SpokenCollocationsIndex::encode_from_records(&poisoned_llr, &[]).unwrap();
        assert!(SpokenCollocationsIndex::from_bytes(bytes).is_err());

        // Tier 2 with ALLOW_STAGE1_RECALL rejected even with valid CRC.
        let poisoned_recall = vec![SpokenPhraseSourceRecord {
            reading: "cao dan".into(),
            surface: "操蛋".into(),
            register_tier: RegisterTier::BluntEmotionalSlang,
            flags: PHRASE_FLAG_ALLOW_STAGE1_RECALL,
            llr_q20: 0,
        }];
        let bytes = SpokenCollocationsIndex::encode_from_records(&poisoned_recall, &[]).unwrap();
        assert!(SpokenCollocationsIndex::from_bytes(bytes).is_err());

        // Tier 2 V...O with non-zero PMI rejected even with valid CRC.
        let poisoned_vo = vec![SeparableVoSourceRecord {
            v_char: '操',
            o_char: '蛋',
            v_syl: "cao".into(),
            o_syl: "dan".into(),
            max_gap_syls: 2,
            register_tier: RegisterTier::BluntEmotionalSlang,
            pmi_centinats: 50,
        }];
        let bytes = SpokenCollocationsIndex::encode_from_records(&[], &poisoned_vo).unwrap();
        assert!(SpokenCollocationsIndex::from_bytes(bytes).is_err());
    }

    #[test]
    fn vo_three_char_complement_symmetry_and_zero_alloc_prefilters() {
        let (phrases, mut vo_skips) = sample_records();
        vo_skips.push(SeparableVoSourceRecord {
            v_char: '丢',
            o_char: '人',
            v_syl: "diu".into(),
            o_syl: "ren".into(),
            max_gap_syls: 4,
            register_tier: RegisterTier::Neutral,
            pmi_centinats: 150,
        });
        let idx = SpokenCollocationsIndex::from_synthetic_records(&phrases, &vo_skips).unwrap();

        // Zero-alloc prefilters: positive, negative, and Tier-2 exclusion.
        assert!(idx.has_reading("shuai guo"));
        assert!(!idx.has_reading("mei you"));
        assert!(
            !idx.has_reading("cao dan"),
            "Tier-2-only reading must not trigger Stage-1 scoring/recall"
        );
        assert!(idx.has_any_vo_pair(&["bang", "le", "ge", "mang"]));
        assert!(idx.has_any_vo_pair(&["diu", "jin", "le", "ren"]));
        assert!(!idx.has_any_vo_pair(&["jin", "tian", "tian", "qi"]));
        assert!(!idx.has_any_vo_pair(&["diu", "ren"])); // gap == 0 < 1

        // 3-char V+resultative complement symmetry: `["丢尽了", "人"]` and `["丢", "进", "了", "人"]`
        // earn the exact same V...O skip bonus (preventing asymmetric regression).
        let m_3char = idx.separable_vo_skip_bonus_and_anchors(
            &["丢尽了".into(), "人".into()],
            &["diu jin le".into(), "ren".into()],
        );
        let m_split = idx.separable_vo_skip_bonus_and_anchors(
            &["丢".into(), "进".into(), "了".into(), "人".into()],
            &["diu".into(), "jin".into(), "le".into(), "ren".into()],
        );
        assert!((m_3char.bonus - 1.50 * 3.1).abs() < 1e-5);
        assert!((m_split.bonus - 1.50 * 3.1).abs() < 1e-5);
        assert_eq!(m_3char.single_anchor_count(), 1);
        assert_eq!(m_split.single_anchor_count(), 2);
        assert!(m_3char.has_explicit_intervening && !m_3char.v_is_single && m_3char.o_is_single);
        assert_eq!((m_3char.v_syl_pos, m_3char.o_syl_pos), (0, 3));

        // 3-4 char modifier-prefixed O-anchor (`["帮", "了一个忙"]` / `["帮", "个大忙"]`).
        let m_o4 = idx.separable_vo_skip_bonus_and_anchors(
            &["帮".into(), "了一个忙".into()],
            &["bang".into(), "le yi ge mang".into()],
        );
        assert!((m_o4.bonus - 1.50 * 3.1).abs() < 1e-5);
        assert_eq!(m_o4.single_anchor_count(), 1);

        // 3-char interrogative V-follower (`发什么...火`), 4-char negative-directional V (`请不下来...假`),
        // and demonstrative/kind intervening morphemes (`上这种当`).
        let mut vo_ext = vo_skips;
        vo_ext.push(SeparableVoSourceRecord {
            v_char: '发',
            o_char: '火',
            v_syl: "fa".into(),
            o_syl: "huo".into(),
            max_gap_syls: 4,
            register_tier: RegisterTier::Neutral,
            pmi_centinats: 160,
        });
        vo_ext.push(SeparableVoSourceRecord {
            v_char: '上',
            o_char: '当',
            v_syl: "shang".into(),
            o_syl: "dang".into(),
            max_gap_syls: 4,
            register_tier: RegisterTier::Neutral,
            pmi_centinats: 150,
        });
        let idx_ext = SpokenCollocationsIndex::from_synthetic_records(&phrases, &vo_ext).unwrap();
        let m_fa = idx_ext.separable_vo_skip_bonus_and_anchors(
            &["冲".into(), "我".into(), "发什么".into(), "火".into()],
            &["chong".into(), "wo".into(), "fa shen me".into(), "huo".into()],
        );
        assert!((m_fa.bonus - 1.60 * 3.1).abs() < 1e-5);
        assert_eq!(m_fa.single_anchor_count(), 1);
        assert_eq!((m_fa.v_char, m_fa.o_char), ('发', '火'));
        assert_eq!((m_fa.v_syl_pos, m_fa.o_syl_pos), (2, 5));
        let m_qing = idx_ext.separable_vo_skip_bonus_and_anchors(
            &["请不下来".into(), "假".into()],
            &["qing bu xia lai".into(), "jia".into()],
        );
        assert!((m_qing.bonus - MAX_VO_SKIP_BONUS).abs() < 1e-5);
        assert_eq!(m_qing.single_anchor_count(), 1);
        assert_eq!((m_qing.v_syl_pos, m_qing.o_syl_pos), (0, 4));
        let m_dang = idx_ext.separable_vo_skip_bonus_and_anchors(
            &["少".into(), "上".into(), "这种".into(), "当".into()],
            &["shao".into(), "shang".into(), "zhe zhong".into(), "dang".into()],
        );
        assert!((m_dang.bonus - 1.50 * 1.95).abs() < 1e-5);
        assert!(m_dang.has_explicit_intervening);
        assert_eq!((m_dang.v_char, m_dang.o_char), ('上', '当'));

        // Compound-noun guard remains intact: `帮派...忙` still scores 0.0.
        assert_eq!(
            idx.separable_vo_skip_bonus(
                &["帮派".into(), "的".into(), "忙".into()],
                &["bang pai".into(), "de".into(), "mang".into()],
            ),
            0.0
        );

        // Precomputed `collect_vo_pairs_for_syls` + `evaluate_precomputed_vo_pairs` MUST be 100%
        // morphologically identical to `separable_vo_skip_bonus_and_anchors` across every pattern!
        let cases: &[(&[&str], &[&str])] = &[
            (&["帮派", "的", "忙"], &["bang pai", "de", "mang"]),
            (&["丢尽了", "人"], &["diu jin le", "ren"]),
            (&["丢", "进了", "人"], &["diu", "jin le", "ren"]),
            (&["请", "明天", "假"], &["qing", "ming tian", "jia"]),
            (&["请不下来", "假"], &["qing bu xia lai", "jia"]),
            (&["冲", "我", "发什么", "火"], &["chong", "wo", "fa shen me", "huo"]),
            (&["少", "上", "这种", "当"], &["shao", "shang", "zhe zhong", "dang"]),
            (&["帮", "个", "大忙"], &["bang", "ge", "da mang"]),
            (&["别", "掉", "这个大链"], &["bie", "diao", "zhe ge da lian"]),
        ];
        let mut active_vo_pairs = Vec::new();
        for &(terms_raw, readings_raw) in cases {
            let terms: Vec<String> = terms_raw.iter().map(|s| (*s).into()).collect();
            let readings: Vec<String> = readings_raw.iter().map(|s| (*s).into()).collect();
            let syls: Vec<&str> = readings_raw
                .iter()
                .flat_map(|r| r.split_ascii_whitespace())
                .collect();
            idx_ext.collect_vo_pairs_for_syls(&syls, &mut active_vo_pairs);
            let mut flat_chars = Vec::new();
            let mut flat_term_ids = Vec::new();
            let mut term_syl_counts = Vec::new();
            for (tid, (t, r)) in terms.iter().zip(&readings).enumerate() {
                let cnt = r.split_ascii_whitespace().count();
                term_syl_counts.push(cnt);
                for ch in t.chars() {
                    flat_chars.push(ch);
                    flat_term_ids.push(tid);
                }
            }
            let expected = idx_ext.separable_vo_skip_bonus_and_anchors(&terms, &readings);
            let actual = evaluate_precomputed_vo_pairs(
                &active_vo_pairs,
                &flat_chars,
                &flat_term_ids,
                &term_syl_counts,
            );
            assert_eq!(
                actual, expected,
                "precomputed VO evaluation diverged on {terms:?}"
            );
        }
    }
}
