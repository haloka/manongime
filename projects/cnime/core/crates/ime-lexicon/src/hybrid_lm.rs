use std::io;
use std::path::Path;

use crate::format_v5::{crc32, invalid};
use crate::storage::Storage;
use crate::{ContinuationScorer, WordTransitionModel};

const MAGIC: &[u8; 8] = b"CNIMELM1";
const VERSION: u32 = 1;
const VERSION_V2: u32 = 2;
const HEADER_LEN: usize = 72;
const QUANT_SCALE: f32 = 1024.0;
const UNK_ID: u16 = 0;
const BOS_ID: u16 = 1;
const WORD_UNK_ID: u32 = 0;
const WORD_BOS_ID: u32 = 1;
const MAX_WORD_VOCAB_V2: usize = 4_000_000;

fn quantize_neg_ln(prob: f64) -> u16 {
    let clamped = prob.clamp(1e-18, 1.0);
    let q = (-clamped.ln() * f64::from(QUANT_SCALE)).round();
    (q as u64).min(u16::MAX as u64) as u16
}

fn dequantize_ln(q: u16) -> f32 {
    -(f32::from(q) / QUANT_SCALE)
}

/// Candidate returned by zero-copy forward next-word prediction on `HybridLanguageModel`.
#[derive(Clone, Debug, PartialEq)]
pub struct NextWordCandidate {
    pub text: String,
    pub score: f32,
    pub hit_trigram: bool,
    pub char_fallback: bool,
}

const NEXT_WORD_MAX_WBI_SCAN: usize = 2_048;
const NEXT_WORD_MAX_CBI_SCAN: usize = 512;
const NEXT_WORD_LAMBDA_PMI: f32 = 0.25;
const NEXT_WORD_BETA_TRI: f32 = 0.60;
const NEXT_WORD_BETA_LEN: f32 = 0.35;
const NEXT_WORD_BETA_PREFIX: f32 = 0.35;
const NEXT_WORD_GAMMA_STOP: f32 = 1.20;
const NEXT_WORD_CHAR_FALLBACK_PENALTY: f32 = 1.50;
pub const NEXT_WORD_STOPWORDS: [&str; 10] = ["的", "了", "是", "在", "和", "也", "就", "都", "而", "及"];

/// Right-attaching Chinese sentence/clause-final modal clitics.
/// Valid at clause/sentence tail (and tail stacks like `了吧`/`吧啊`), but never exempt as the
/// left character of an unpunctuated mid-span split of a trusted 2-syllable dictionary word.
#[must_use]
pub const fn is_clause_final_modal_clitic(ch: char) -> bool {
    matches!(
        ch,
        '吗' | '呢'
            | '吧'
            | '啊'
            | '呀'
            | '嘛'
            | '啦'
            | '呗'
            | '咯'
            | '喽'
            | '呐'
            | '哇'
            | '哟'
            | '哩'
            | '嘞'
            | '哦'
            | '噢'
            | '呵'
            | '啵'
    )
}

/// Structural and aspectual particles that legitimately occur inside a clause.
#[must_use]
pub const fn is_medial_structural_particle(ch: char) -> bool {
    matches!(ch, '的' | '地' | '得' | '了' | '着' | '过' | '们')
}

/// Bounded char-level cross-comma interpolation alpha (max positive bias over 2 chars = +0.675 nats).
pub const COMMA_CHAR_ALPHA: f32 = 0.25;
/// Bounded word-level cross-comma PMI interpolation alpha.
pub const COMMA_WORD_ALPHA: f32 = 0.45;

/// Extracts the immediately preceding continuous Han slice (length `2..=12`) before an
/// intra-sentence comma (`，` / `、` / Han-adjacent `,`), strictly isolated by sentence
/// terminators (`。！？；!?;\n\r`). Never modifies `trailing_han_slice` or `extract_trailing_words`.
#[must_use]
pub fn extract_intra_sentence_pre_comma_han(history: &str) -> Option<&str> {
    let sentence = history
        .rsplit(['。', '！', '？', '；', '!', '?', ';', '\n', '\r'])
        .next()?;
    let trimmed = sentence.trim_end_matches([' ', '\u{3000}']);
    let last = trimmed.chars().next_back()?;
    if !matches!(last, '，' | '、' | ',') {
        return None;
    }
    let before_comma = &trimmed[..trimmed.len() - last.len_utf8()];
    let pre_han = HybridLanguageModel::trailing_han_slice(before_comma, 12);
    (pre_han.chars().count() >= 2).then_some(pre_han)
}

/// Returns `true` when `text` ends with a sentence-final modal particle (`吗/呢/吧/啊/嘛/...`)
/// where Chinese clause syntax is already closed and generic next-word popups are noise.
/// Keeps `了` (high-value mid-sentence verb complements) and lexicalized `什么/怎么/这么/那么/多么`.
#[must_use]
pub fn is_sentence_final_modal_tail(text: &str) -> bool {
    let Some(last) = text.chars().next_back() else {
        return true;
    };
    if is_clause_final_modal_clitic(last) {
        return true;
    }
    last == '么'
        && !text.ends_with("什么")
        && !text.ends_with("怎么")
        && !text.ends_with("这么")
        && !text.ends_with("那么")
        && !text.ends_with("多么")
}

fn is_all_same_char(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let mut count = 1_usize;
    for ch in chars {
        if ch != first {
            return false;
        }
        count += 1;
    }
    count >= 2
}

/// Returns `true` for chat interjections and 3+ char single-character reduplications (`哈哈哈`, `呵呵`, ...)
/// that should only surface from personal user history rather than public LM recall.
#[must_use]
pub fn is_public_noise_interjection(text: &str) -> bool {
    matches!(
        text,
        "哈哈"
            | "哈哈哈"
            | "哈哈哈哈"
            | "呵呵"
            | "呵呵呵"
            | "嘿嘿"
            | "嘻嘻"
            | "呜呜"
            | "呜呜呜"
            | "嗯嗯"
            | "啊啊"
            | "啊啊啊"
            | "哦哦"
            | "噢噢"
            | "啧啧"
            | "嘎嘎"
            | "啦啦"
            | "喵喵"
    ) || (text.chars().count() >= 3 && is_all_same_char(text))
}

#[derive(Clone, Debug)]
pub struct HybridLmBuildInput {
    pub words: Vec<(String, f64, f64)>,          // (token, unigram_prob, backoff_gamma)
    pub chars: Vec<(char, f64, f64)>,            // (char, unigram_prob, backoff_gamma)
    pub word_bigrams: Vec<(u16, u16, f64, f64)>, // (w1, w2, prob, gamma)
    pub word_trigrams: Vec<(u16, u16, u16, f64)>, // (w1, w2, w3, prob)
    pub char_bigrams: Vec<(u16, u16, f64, f64)>, // (c1, c2, prob, gamma)
    pub char_trigrams: Vec<(u16, u16, u16, f64)>, // (c1, c2, c3, prob)
}

#[derive(Clone, Debug)]
pub struct HybridLmBuildInputV2 {
    pub words: Vec<(String, f64, f64)>,           // (token, unigram_prob, backoff_gamma)
    pub chars: Vec<(char, f64, f64)>,             // (char, unigram_prob, backoff_gamma)
    pub word_bigrams: Vec<(u32, u32, f64, f64)>,  // (w1, w2, prob, gamma)
    pub word_trigrams: Vec<(u32, u32, u32, f64)>, // (w1, w2, w3, prob)
    pub char_bigrams: Vec<(u16, u16, f64, f64)>,  // (c1, c2, prob, gamma)
    pub char_trigrams: Vec<(u16, u16, u16, f64)>, // (c1, c2, c3, prob)
}

pub fn encode_hybrid_lm(mut input: HybridLmBuildInput) -> io::Result<Vec<u8>> {
    if input.words.len() < 2 || input.words.len() > u16::MAX as usize {
        return Err(invalid("hybrid lm word vocab out of bounds"));
    }
    if input.chars.len() < 2 || input.chars.len() > 32768 {
        return Err(invalid("hybrid lm char vocab out of bounds"));
    }

    input
        .word_bigrams
        .sort_unstable_by_key(|&(w1, w2, _, _)| (w1, w2));
    input.word_bigrams.dedup_by_key(|x| (x.0, x.1));
    input
        .word_trigrams
        .sort_unstable_by_key(|&(w1, w2, w3, _)| (w1, w2, w3));
    input.word_trigrams.dedup_by_key(|x| (x.0, x.1, x.2));
    input
        .char_bigrams
        .sort_unstable_by_key(|&(c1, c2, _, _)| (c1, c2));
    input.char_bigrams.dedup_by_key(|x| (x.0, x.1));
    input
        .char_trigrams
        .sort_unstable_by_key(|&(c1, c2, c3, _)| (c1, c2, c3));
    input.char_trigrams.dedup_by_key(|x| (x.0, x.1, x.2));

    let word_vocab_size = input.words.len();
    let char_vocab_size = input.chars.len();

    let mut out = vec![0_u8; HEADER_LEN];

    // 1. Word vocab section
    let word_vocab_off = out.len();
    for (tok, p, bo) in &input.words {
        let tb = tok.as_bytes();
        if tb.len() > 255 {
            return Err(invalid("hybrid lm word exceeds 255 bytes"));
        }
        out.push(tb.len() as u8);
        out.extend_from_slice(tb);
        out.extend_from_slice(&quantize_neg_ln(*p).to_le_bytes());
        out.extend_from_slice(&quantize_neg_ln(*bo).to_le_bytes());
    }

    // 2. Char vocab section
    let char_vocab_off = out.len();
    for &(ch, p, bo) in &input.chars {
        out.extend_from_slice(&(ch as u32).to_le_bytes());
        out.extend_from_slice(&quantize_neg_ln(p).to_le_bytes());
        out.extend_from_slice(&quantize_neg_ln(bo).to_le_bytes());
    }

    // 3. Word bigrams: dir[(word_vocab_size + 1) * 4B] + records[6B: w2:u16, p:u16, bo:u16]
    let wbi_dir_off = out.len();
    write_u16_bucketed(&mut out, word_vocab_size, &input.word_bigrams, |r| r.0, |buf, r| {
        buf.extend_from_slice(&r.1.to_le_bytes());
        buf.extend_from_slice(&quantize_neg_ln(r.2).to_le_bytes());
        buf.extend_from_slice(&quantize_neg_ln(r.3).to_le_bytes());
    });

    // 4. Word trigrams: dir[(word_vocab_size + 1) * 4B] + records[6B: w2:u16, w3:u16, p:u16]
    let wtri_dir_off = out.len();
    write_u16_bucketed(&mut out, word_vocab_size, &input.word_trigrams, |r| r.0, |buf, r| {
        buf.extend_from_slice(&r.1.to_le_bytes());
        buf.extend_from_slice(&r.2.to_le_bytes());
        buf.extend_from_slice(&quantize_neg_ln(r.3).to_le_bytes());
    });

    // 5. Char bigrams: dir[(char_vocab_size + 1) * 4B] + records[6B: c2:u16, p:u16, bo:u16]
    let cbi_dir_off = out.len();
    write_u16_bucketed(&mut out, char_vocab_size, &input.char_bigrams, |r| r.0, |buf, r| {
        buf.extend_from_slice(&r.1.to_le_bytes());
        buf.extend_from_slice(&quantize_neg_ln(r.2).to_le_bytes());
        buf.extend_from_slice(&quantize_neg_ln(r.3).to_le_bytes());
    });

    // 6. Char trigrams: dir[(char_vocab_size + 1) * 4B] + records[6B: c2:u16, c3:u16, p:u16]
    let ctri_dir_off = out.len();
    write_u16_bucketed(&mut out, char_vocab_size, &input.char_trigrams, |r| r.0, |buf, r| {
        buf.extend_from_slice(&r.1.to_le_bytes());
        buf.extend_from_slice(&r.2.to_le_bytes());
        buf.extend_from_slice(&quantize_neg_ln(r.3).to_le_bytes());
    });

    let total_len = out.len() as u64;
    out[..8].copy_from_slice(MAGIC);
    out[8..12].copy_from_slice(&VERSION.to_le_bytes());
    out[12..16].copy_from_slice(&(HEADER_LEN as u32).to_le_bytes());
    out[16..24].copy_from_slice(&total_len.to_le_bytes());
    out[28..32].copy_from_slice(&(word_vocab_size as u32).to_le_bytes());
    out[32..36].copy_from_slice(&(char_vocab_size as u32).to_le_bytes());
    out[36..40].copy_from_slice(&(input.word_bigrams.len() as u32).to_le_bytes());
    out[40..44].copy_from_slice(&(input.word_trigrams.len() as u32).to_le_bytes());
    out[44..48].copy_from_slice(&(input.char_bigrams.len() as u32).to_le_bytes());
    out[48..52].copy_from_slice(&(input.char_trigrams.len() as u32).to_le_bytes());
    out[52..56].copy_from_slice(&(word_vocab_off as u32).to_le_bytes());
    out[56..60].copy_from_slice(&(char_vocab_off as u32).to_le_bytes());
    out[60..64].copy_from_slice(&(wbi_dir_off as u32).to_le_bytes());
    out[64..68].copy_from_slice(&(wtri_dir_off as u32).to_le_bytes());
    out[68..72].copy_from_slice(&(cbi_dir_off as u32).to_le_bytes());
    // Note ctri_dir_off follows cbi section cleanly (computed on parse).
    let _ = ctri_dir_off;
    let csum = crc32(&out[HEADER_LEN..]);
    out[24..28].copy_from_slice(&csum.to_le_bytes());
    Ok(out)
}

pub fn encode_hybrid_lm_v2(mut input: HybridLmBuildInputV2) -> io::Result<Vec<u8>> {
    if input.words.len() < 2 || input.words.len() > MAX_WORD_VOCAB_V2 {
        return Err(invalid("hybrid lm v2 word vocab out of bounds"));
    }
    if input.chars.len() < 2 || input.chars.len() > 32768 {
        return Err(invalid("hybrid lm v2 char vocab out of bounds"));
    }

    input
        .word_bigrams
        .sort_unstable_by_key(|&(w1, w2, _, _)| (w1, w2));
    input.word_bigrams.dedup_by_key(|x| (x.0, x.1));
    input
        .word_trigrams
        .sort_unstable_by_key(|&(w1, w2, w3, _)| (w1, w2, w3));
    input.word_trigrams.dedup_by_key(|x| (x.0, x.1, x.2));
    input
        .char_bigrams
        .sort_unstable_by_key(|&(c1, c2, _, _)| (c1, c2));
    input.char_bigrams.dedup_by_key(|x| (x.0, x.1));
    input
        .char_trigrams
        .sort_unstable_by_key(|&(c1, c2, c3, _)| (c1, c2, c3));
    input.char_trigrams.dedup_by_key(|x| (x.0, x.1, x.2));

    let word_vocab_size = input.words.len();
    let char_vocab_size = input.chars.len();

    let mut out = vec![0_u8; HEADER_LEN];

    let word_vocab_off = out.len();
    for (tok, p, bo) in &input.words {
        let tb = tok.as_bytes();
        if tb.len() > 255 {
            return Err(invalid("hybrid lm word exceeds 255 bytes"));
        }
        out.push(tb.len() as u8);
        out.extend_from_slice(tb);
        out.extend_from_slice(&quantize_neg_ln(*p).to_le_bytes());
        out.extend_from_slice(&quantize_neg_ln(*bo).to_le_bytes());
    }

    let char_vocab_off = out.len();
    for &(ch, p, bo) in &input.chars {
        out.extend_from_slice(&(ch as u32).to_le_bytes());
        out.extend_from_slice(&quantize_neg_ln(p).to_le_bytes());
        out.extend_from_slice(&quantize_neg_ln(bo).to_le_bytes());
    }

    let wbi_dir_off = out.len();
    write_u32_bucketed(&mut out, word_vocab_size, &input.word_bigrams, |r| r.0, |buf, r| {
        buf.extend_from_slice(&r.1.to_le_bytes());
        buf.extend_from_slice(&quantize_neg_ln(r.2).to_le_bytes());
        buf.extend_from_slice(&quantize_neg_ln(r.3).to_le_bytes());
    });

    let wtri_dir_off = out.len();
    write_u32_bucketed(&mut out, word_vocab_size, &input.word_trigrams, |r| r.0, |buf, r| {
        buf.extend_from_slice(&r.1.to_le_bytes());
        buf.extend_from_slice(&r.2.to_le_bytes());
        buf.extend_from_slice(&quantize_neg_ln(r.3).to_le_bytes());
    });

    let cbi_dir_off = out.len();
    write_u16_bucketed(&mut out, char_vocab_size, &input.char_bigrams, |r| r.0, |buf, r| {
        buf.extend_from_slice(&r.1.to_le_bytes());
        buf.extend_from_slice(&quantize_neg_ln(r.2).to_le_bytes());
        buf.extend_from_slice(&quantize_neg_ln(r.3).to_le_bytes());
    });

    let ctri_dir_off = out.len();
    write_u16_bucketed(&mut out, char_vocab_size, &input.char_trigrams, |r| r.0, |buf, r| {
        buf.extend_from_slice(&r.1.to_le_bytes());
        buf.extend_from_slice(&r.2.to_le_bytes());
        buf.extend_from_slice(&quantize_neg_ln(r.3).to_le_bytes());
    });
    let _ = ctri_dir_off;

    let total_len = out.len() as u64;
    if total_len > crate::format_v5::MAX_FILE_BYTES as u64 {
        return Err(invalid("hybrid lm v2 exceeds MAX_FILE_BYTES"));
    }
    let to_u32 = |v: usize| u32::try_from(v).map_err(|_| invalid("hybrid lm offset overflow"));

    out[..8].copy_from_slice(MAGIC);
    out[8..12].copy_from_slice(&VERSION_V2.to_le_bytes());
    out[12..16].copy_from_slice(&(HEADER_LEN as u32).to_le_bytes());
    out[16..24].copy_from_slice(&total_len.to_le_bytes());
    out[28..32].copy_from_slice(&to_u32(word_vocab_size)?.to_le_bytes());
    out[32..36].copy_from_slice(&to_u32(char_vocab_size)?.to_le_bytes());
    out[36..40].copy_from_slice(&to_u32(input.word_bigrams.len())?.to_le_bytes());
    out[40..44].copy_from_slice(&to_u32(input.word_trigrams.len())?.to_le_bytes());
    out[44..48].copy_from_slice(&to_u32(input.char_bigrams.len())?.to_le_bytes());
    out[48..52].copy_from_slice(&to_u32(input.char_trigrams.len())?.to_le_bytes());
    out[52..56].copy_from_slice(&to_u32(word_vocab_off)?.to_le_bytes());
    out[56..60].copy_from_slice(&to_u32(char_vocab_off)?.to_le_bytes());
    out[60..64].copy_from_slice(&to_u32(wbi_dir_off)?.to_le_bytes());
    out[64..68].copy_from_slice(&to_u32(wtri_dir_off)?.to_le_bytes());
    out[68..72].copy_from_slice(&to_u32(cbi_dir_off)?.to_le_bytes());
    let csum = crc32(&out[HEADER_LEN..]);
    out[24..28].copy_from_slice(&csum.to_le_bytes());
    Ok(out)
}

fn write_u32_bucketed<T>(
    out: &mut Vec<u8>,
    vocab_size: usize,
    items: &[T],
    bucket_of: impl Fn(&T) -> u32,
    mut write_rec: impl FnMut(&mut Vec<u8>, &T),
) {
    let mut counts = vec![0_u32; vocab_size];
    for item in items {
        let b = bucket_of(item) as usize;
        if b < vocab_size {
            counts[b] += 1;
        }
    }
    let mut acc = 0_u32;
    out.extend_from_slice(&acc.to_le_bytes());
    for c in counts {
        acc += c;
        out.extend_from_slice(&acc.to_le_bytes());
    }
    for item in items {
        write_rec(out, item);
    }
}

fn write_u16_bucketed<T>(
    out: &mut Vec<u8>,
    vocab_size: usize,
    items: &[T],
    bucket_of: impl Fn(&T) -> u16,
    mut write_rec: impl FnMut(&mut Vec<u8>, &T),
) {
    let mut counts = vec![0_u32; vocab_size];
    for item in items {
        let b = usize::from(bucket_of(item));
        if b < vocab_size {
            counts[b] += 1;
        }
    }
    let mut acc = 0_u32;
    out.extend_from_slice(&acc.to_le_bytes());
    for c in counts {
        acc += c;
        out.extend_from_slice(&acc.to_le_bytes());
    }
    for item in items {
        write_rec(out, item);
    }
}

#[inline]
fn hash_bytes(bytes: &[u8]) -> usize {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h ^= h >> 33;
    h as usize
}

#[inline]
fn hash_u32(v: u32) -> usize {
    let mut h = u64::from(v).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^= h >> 32;
    h as usize
}

/// Zero-copy mmap Hybrid Word+Char Modified Kneser-Ney 3-gram (`CNIMELM1`).
pub struct HybridLanguageModel {
    storage: Storage,
    word_id_v2: bool,
    /// Open-addressing hash table storing `0` (empty) or `word_id + 1`.
    word_slots: Box<[u32]>,
    /// Byte offset of `[blen: u8][utf8][pq: u16][boq: u16]` in `storage.bytes()` for each word ID.
    word_offsets: Box<[u32]>,
    /// Han multi-character (`>= 3` chars) word IDs sorted lexicographically by UTF-8 bytes for prefix recall.
    prefix_sorted_ids: Box<[u32]>,
    max_word_chars: usize,
    char_vocab_off: usize,
    /// Open-addressing hash table storing `0` (empty) or `char_id + 1`.
    char_slots: Box<[u32]>,
    word_vocab_size: usize,
    char_vocab_size: usize,
    wbi_dir: usize,
    wbi_recs: usize,
    wbi_cnt: usize,
    wtri_dir: usize,
    wtri_recs: usize,
    wtri_cnt: usize,
    cbi_dir: usize,
    cbi_recs: usize,
    cbi_cnt: usize,
    ctri_dir: usize,
    ctri_recs: usize,
    ctri_cnt: usize,
}

impl HybridLanguageModel {
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::from_storage(Storage::open(path)?)
    }

    /// Maps a model stored as `len` bytes at `offset` inside `file` (an uncompressed
    /// Android APK asset, say) instead of copying it out first.
    ///
    /// # Safety
    /// The underlying file must not be modified or truncated while this model is alive.
    #[allow(unsafe_code)]
    pub unsafe fn open_file_range(file: std::fs::File, offset: u64, len: u64) -> io::Result<Self> {
        let storage = unsafe { Storage::map_range(file, offset, len)? };
        Self::from_storage(storage)
    }

    /// Maps a model from a trusted read-only byte range (e.g. a SHA-256 verified APK asset),
    /// validating header and directory bounds without forcing a full-file CRC32 page-in.
    ///
    /// # Safety
    /// The underlying file must not be modified or truncated while this model is alive.
    #[allow(unsafe_code)]
    pub unsafe fn open_file_range_trusted(
        file: std::fs::File,
        offset: u64,
        len: u64,
    ) -> io::Result<Self> {
        let storage = unsafe { Storage::map_range(file, offset, len)? };
        Self::from_storage_with_options(storage, false)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> io::Result<Self> {
        Self::from_storage(Storage::owned(bytes))
    }

    fn from_storage(storage: Storage) -> io::Result<Self> {
        Self::from_storage_with_options(storage, true)
    }

    fn from_storage_with_options(storage: Storage, verify_crc: bool) -> io::Result<Self> {
        let data = storage.bytes();
        if data.len() < HEADER_LEN || data.len() > crate::format_v5::MAX_FILE_BYTES || &data[..8] != MAGIC {
            return Err(invalid("invalid CNIMELM1 magic or header"));
        }
        let version = read_u32(data, 8)?;
        let hlen = read_u32(data, 12)? as usize;
        let flen = read_u64(data, 16)?;
        let stored_crc = read_u32(data, 24)?;
        if !(version == VERSION || version == VERSION_V2)
            || hlen != HEADER_LEN
            || flen != data.len() as u64
        {
            return Err(invalid("CNIMELM1 header mismatch"));
        }
        let word_id_v2 = version == VERSION_V2;
        if verify_crc && crc32(&data[HEADER_LEN..]) != stored_crc {
            return Err(invalid("CNIMELM1 crc32 mismatch"));
        }

        let word_vocab_size = read_u32(data, 28)? as usize;
        let char_vocab_size = read_u32(data, 32)? as usize;
        let wbi_cnt = read_u32(data, 36)? as usize;
        let wtri_cnt = read_u32(data, 40)? as usize;
        let cbi_cnt = read_u32(data, 44)? as usize;
        let ctri_cnt = read_u32(data, 48)? as usize;
        let word_vocab_off = read_u32(data, 52)? as usize;
        let char_vocab_off = read_u32(data, 56)? as usize;
        let wbi_dir = read_u32(data, 60)? as usize;
        let wtri_dir = read_u32(data, 64)? as usize;
        let cbi_dir = read_u32(data, 68)? as usize;

        let max_word_vocab = if word_id_v2 {
            MAX_WORD_VOCAB_V2
        } else {
            (u16::MAX as usize) + 1
        };
        const MAX_CHAR_VOCAB_SIZE: usize = (u16::MAX as usize) + 1;
        if !(2..=max_word_vocab).contains(&word_vocab_size)
            || !(2..=MAX_CHAR_VOCAB_SIZE).contains(&char_vocab_size)
            || word_vocab_off != HEADER_LEN
        {
            return Err(invalid("CNIMELM1 invalid vocab dims"));
        }
        if word_vocab_size.checked_mul(5).is_none_or(|min_b| min_b > data.len())
            || char_vocab_size.checked_mul(8).is_none_or(|min_b| min_b > data.len())
        {
            return Err(invalid("CNIMELM1 vocab exceeds file length"));
        }

        let word_slot_len = word_vocab_size
            .checked_mul(2)
            .and_then(usize::checked_next_power_of_two)
            .ok_or_else(|| invalid("CNIMELM1 word slot overflow"))?
            .max(4);
        let word_mask = word_slot_len - 1;
        let mut word_slots = vec![0_u32; word_slot_len].into_boxed_slice();
        let mut word_offsets = vec![0_u32; word_vocab_size].into_boxed_slice();

        let mut pos = word_vocab_off;
        let mut max_word_chars = 1_usize;
        let mut prefix_ids: Vec<u32> = Vec::new();
        for id in 0..word_vocab_size {
            let rec_off = u32::try_from(pos).map_err(|_| invalid("word vocab offset overflow"))?;
            let blen = *data.get(pos).ok_or_else(|| invalid("word len eof"))? as usize;
            pos = pos.checked_add(1).ok_or_else(|| invalid("word offset overflow"))?;
            let word_end = pos.checked_add(blen).ok_or_else(|| invalid("word end overflow"))?;
            let raw = data
                .get(pos..word_end)
                .ok_or_else(|| invalid("word bytes eof"))?;
            pos = word_end;
            let s = std::str::from_utf8(raw).map_err(|_| invalid("non-utf8 word"))?;
            let _pq = read_u16(data, pos)?;
            let _boq = read_u16(data, pos.checked_add(2).ok_or_else(|| invalid("word bo offset overflow"))?)?;
            pos = pos.checked_add(4).ok_or_else(|| invalid("word trailer overflow"))?;
            max_word_chars = max_word_chars.max(s.chars().count());
            word_offsets[id] = rec_off;
            if id >= 4 && s.chars().count() >= 3 && s.chars().all(is_han) {
                prefix_ids.push(id as u32);
            }

            let mut slot = hash_bytes(raw) & word_mask;
            loop {
                let cur = word_slots[slot];
                if cur == 0 {
                    word_slots[slot] = (id as u32) + 1;
                    break;
                }
                let existing_id = (cur - 1) as usize;
                let ex_off = word_offsets[existing_id] as usize;
                let ex_len = usize::from(data[ex_off]);
                if &data[ex_off + 1..ex_off + 1 + ex_len] == raw {
                    word_slots[slot] = (id as u32) + 1;
                    break;
                }
                slot = (slot + 1) & word_mask;
            }
        }
        if pos != char_vocab_off {
            return Err(invalid("CNIMELM1 char_vocab_off mismatch"));
        }
        prefix_ids.sort_unstable_by(|&a, &b| {
            let off_a = word_offsets[a as usize] as usize;
            let len_a = usize::from(data[off_a]);
            let off_b = word_offsets[b as usize] as usize;
            let len_b = usize::from(data[off_b]);
            data[off_a + 1..off_a + 1 + len_a].cmp(&data[off_b + 1..off_b + 1 + len_b])
        });
        let prefix_sorted_ids = prefix_ids.into_boxed_slice();

        let char_slot_len = char_vocab_size
            .checked_mul(2)
            .and_then(usize::checked_next_power_of_two)
            .ok_or_else(|| invalid("CNIMELM1 char slot overflow"))?
            .max(4);
        let char_mask = char_slot_len - 1;
        let mut char_slots = vec![0_u32; char_slot_len].into_boxed_slice();
        for id in 0..char_vocab_size {
            let cp = read_u32(data, pos)?;
            let next_pos = pos.checked_add(8).ok_or_else(|| invalid("char offset overflow"))?;
            let _ = data
                .get(pos + 4..next_pos)
                .ok_or_else(|| invalid("char probs eof"))?;
            pos = next_pos;
            let _ = char::from_u32(cp).ok_or_else(|| invalid("invalid char codepoint"))?;

            let mut slot = hash_u32(cp) & char_mask;
            loop {
                let cur = char_slots[slot];
                if cur == 0 {
                    char_slots[slot] = (id as u32) + 1;
                    break;
                }
                let existing_id = (cur - 1) as usize;
                let ex_cp = read_u32(data, char_vocab_off + existing_id * 8)?;
                if ex_cp == cp {
                    char_slots[slot] = (id as u32) + 1;
                    break;
                }
                slot = (slot + 1) & char_mask;
            }
        }
        if pos != wbi_dir {
            return Err(invalid("CNIMELM1 wbi_dir mismatch"));
        }

        let wdir_bytes = (word_vocab_size + 1)
            .checked_mul(4)
            .ok_or_else(|| invalid("CNIMELM1 wdir overflow"))?;
        let cdir_bytes = (char_vocab_size + 1)
            .checked_mul(4)
            .ok_or_else(|| invalid("CNIMELM1 cdir overflow"))?;
        let wbi_stride = if word_id_v2 { 8_usize } else { 6_usize };
        let wtri_stride = if word_id_v2 { 10_usize } else { 6_usize };
        let wbi_bytes = wbi_cnt
            .checked_mul(wbi_stride)
            .ok_or_else(|| invalid("CNIMELM1 wbi overflow"))?;
        let wtri_bytes = wtri_cnt
            .checked_mul(wtri_stride)
            .ok_or_else(|| invalid("CNIMELM1 wtri overflow"))?;
        let cbi_bytes = cbi_cnt.checked_mul(6).ok_or_else(|| invalid("CNIMELM1 cbi overflow"))?;
        let ctri_bytes = ctri_cnt.checked_mul(6).ok_or_else(|| invalid("CNIMELM1 ctri overflow"))?;

        let wbi_recs = wbi_dir.checked_add(wdir_bytes).ok_or_else(|| invalid("CNIMELM1 wbi_recs overflow"))?;
        let wtri_recs = wtri_dir.checked_add(wdir_bytes).ok_or_else(|| invalid("CNIMELM1 wtri_recs overflow"))?;
        let cbi_recs = cbi_dir.checked_add(cdir_bytes).ok_or_else(|| invalid("CNIMELM1 cbi_recs overflow"))?;
        let ctri_dir = cbi_recs.checked_add(cbi_bytes).ok_or_else(|| invalid("CNIMELM1 ctri_dir overflow"))?;
        let ctri_recs = ctri_dir.checked_add(cdir_bytes).ok_or_else(|| invalid("CNIMELM1 ctri_recs overflow"))?;
        let expected_end = ctri_recs.checked_add(ctri_bytes).ok_or_else(|| invalid("CNIMELM1 end overflow"))?;

        if wbi_recs.checked_add(wbi_bytes) != Some(wtri_dir)
            || wtri_recs.checked_add(wtri_bytes) != Some(cbi_dir)
            || expected_end != data.len()
        {
            return Err(invalid("CNIMELM1 table bounds mismatch"));
        }

        if verify_crc {
            validate_bucket_dir(data, wbi_dir, word_vocab_size, wbi_cnt)?;
            validate_bucket_dir(data, wtri_dir, word_vocab_size, wtri_cnt)?;
            validate_bucket_dir(data, cbi_dir, char_vocab_size, cbi_cnt)?;
            validate_bucket_dir(data, ctri_dir, char_vocab_size, ctri_cnt)?;
        }

        Ok(Self {
            storage,
            word_id_v2,
            word_slots,
            word_offsets,
            prefix_sorted_ids,
            max_word_chars,
            char_vocab_off,
            char_slots,
            word_vocab_size,
            char_vocab_size,
            wbi_dir,
            wbi_recs,
            wbi_cnt,
            wtri_dir,
            wtri_recs,
            wtri_cnt,
            cbi_dir,
            cbi_recs,
            cbi_cnt,
            ctri_dir,
            ctri_recs,
            ctri_cnt,
        })
    }

    pub fn file_bytes(&self) -> usize {
        self.storage.bytes().len()
    }

    fn lookup_word(&self, word: &str) -> Option<u32> {
        let raw = word.as_bytes();
        let data = self.storage.bytes();
        let mask = self.word_slots.len() - 1;
        let mut slot = hash_bytes(raw) & mask;
        loop {
            let cur = self.word_slots[slot];
            if cur == 0 {
                return None;
            }
            let id = (cur - 1) as usize;
            let off = self.word_offsets[id] as usize;
            let blen = usize::from(data[off]);
            if &data[off + 1..off + 1 + blen] == raw {
                return Some(id as u32);
            }
            slot = (slot + 1) & mask;
        }
    }

    fn word_uni_ln(&self, id: u32) -> Option<f32> {
        let off = *self.word_offsets.get(id as usize)? as usize;
        let data = self.storage.bytes();
        let blen = usize::from(data[off]);
        let p = off + 1 + blen;
        Some(dequantize_ln(u16::from_le_bytes([data[p], data[p + 1]])))
    }

    fn word_uni_bo(&self, id: u32) -> Option<f32> {
        let off = *self.word_offsets.get(id as usize)? as usize;
        let data = self.storage.bytes();
        let blen = usize::from(data[off]);
        let p = off + 3 + blen;
        Some(dequantize_ln(u16::from_le_bytes([data[p], data[p + 1]])))
    }

    fn lookup_char(&self, ch: char) -> Option<u16> {
        let cp = ch as u32;
        let data = self.storage.bytes();
        let mask = self.char_slots.len() - 1;
        let mut slot = hash_u32(cp) & mask;
        loop {
            let cur = self.char_slots[slot];
            if cur == 0 {
                return None;
            }
            let id = (cur - 1) as usize;
            let off = self.char_vocab_off + id * 8;
            let cand_cp = u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]);
            if cand_cp == cp {
                return Some(id as u16);
            }
            slot = (slot + 1) & mask;
        }
    }

    fn char_uni_ln(&self, id: u16) -> Option<f32> {
        let idx = usize::from(id);
        if idx >= self.char_vocab_size {
            return None;
        }
        let data = self.storage.bytes();
        let p = self.char_vocab_off + idx * 8 + 4;
        Some(dequantize_ln(u16::from_le_bytes([data[p], data[p + 1]])))
    }

    fn char_uni_bo(&self, id: u16) -> Option<f32> {
        let idx = usize::from(id);
        if idx >= self.char_vocab_size {
            return None;
        }
        let data = self.storage.bytes();
        let p = self.char_vocab_off + idx * 8 + 6;
        Some(dequantize_ln(u16::from_le_bytes([data[p], data[p + 1]])))
    }

    pub fn word_id(&self, word: &str) -> u32 {
        self.lookup_word(word).unwrap_or(WORD_UNK_ID)
    }

    /// Zero-copy slice of the UTF-8 word string stored in the mapped vocabulary for `id`.
    #[must_use]
    pub fn word_str(&self, id: u32) -> Option<&str> {
        let off = *self.word_offsets.get(id as usize)? as usize;
        let data = self.storage.bytes();
        let blen = usize::from(*data.get(off)?);
        let raw = data.get(off + 1..off + 1 + blen)?;
        std::str::from_utf8(raw).ok()
    }

    /// Zero-copy lookup of the Unicode scalar stored in the mapped char vocabulary for `id`.
    #[must_use]
    pub fn char_at(&self, id: u16) -> Option<char> {
        let idx = usize::from(id);
        if idx >= self.char_vocab_size {
            return None;
        }
        let data = self.storage.bytes();
        let off = self.char_vocab_off + idx * 8;
        let slice = data.get(off..off + 4)?;
        char::from_u32(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    pub fn char_id(&self, ch: char) -> u16 {
        self.lookup_char(ch).unwrap_or(UNK_ID)
    }

    /// Extracts `(prev2, prev1)` from the trailing contiguous Han clause of `left_context`
    /// (max 12 Han chars, strictly truncating at punctuation/whitespace/ASCII/digits) using
    /// 4->1 character reverse maximum matching against `word_vocab`.
    #[must_use]
    pub fn extract_trailing_words(&self, left_context: &str) -> (Option<String>, Option<String>) {
        let clause = Self::trailing_han_slice(left_context, 12);
        if clause.is_empty() {
            return (None, None);
        }
        let mut char_bounds: Vec<usize> = clause.char_indices().map(|(i, _)| i).collect();
        char_bounds.push(clause.len());
        let mut end_idx = char_bounds.len() - 1;
        let mut words: Vec<&str> = Vec::with_capacity(2);
        while end_idx > 0 && words.len() < 2 {
            let max_len = end_idx.min(4);
            let mut matched = None;
            for len in (2..=max_len).rev() {
                let slice = &clause[char_bounds[end_idx - len]..char_bounds[end_idx]];
                if self.lookup_word(slice).is_some() {
                    matched = Some((slice, len));
                    break;
                }
            }
            if let Some((slice, len)) = matched {
                words.push(slice);
                end_idx -= len;
            } else {
                let slice = &clause[char_bounds[end_idx - 1]..char_bounds[end_idx]];
                words.push(slice);
                end_idx -= 1;
            }
        }
        let prev1 = words.first().map(|s| (*s).to_owned());
        let prev2 = words.get(1).map(|s| (*s).to_owned());
        (prev2, prev1)
    }

    /// Zero-copy forward next-word recall combining word 3-gram, word 2-gram, vocabulary prefix
    /// completion, and OOV char 3/2-gram fallback with PMI stopword suppression and noise filtering.
    #[must_use]
    pub fn predict_next_words(
        &self,
        prev2: Option<&str>,
        prev1: &str,
        limit: usize,
    ) -> Vec<NextWordCandidate> {
        if limit == 0 || prev1.is_empty() {
            return Vec::new();
        }
        let prev1_clean = Self::trailing_han_slice(prev1, 12);
        if prev1_clean.is_empty() {
            return Vec::new();
        }
        let prev2_clean = prev2
            .map(|p| Self::trailing_han_slice(p, 12))
            .filter(|s| !s.is_empty());

        let data = self.storage.bytes();
        let mut w2 = self.lookup_word(prev1_clean);
        let mut w1 = prev2_clean.and_then(|p| self.lookup_word(p));
        let mut eff_prev1 = std::borrow::Cow::Borrowed(prev1_clean);
        if w2.is_none() && prev1_clean.chars().count() >= 3 {
            let (sp2, sp1) = self.extract_trailing_words(prev1_clean);
            if let Some(s1) = sp1
                && let Some(found_w2) = self.lookup_word(&s1)
            {
                w2 = Some(found_w2);
                eff_prev1 = std::borrow::Cow::Owned(s1);
                if let Some(s2) = sp2.as_deref()
                    && let Some(found_w1) = self.lookup_word(s2)
                {
                    w1 = Some(found_w1);
                }
            }
        }

        let mut by_text: std::collections::HashMap<String, (f32, bool)> =
            std::collections::HashMap::with_capacity(64);
        let mut consider_entry = |text: &str, uni: f32, lp: f32, hit_tri: bool, extra_bonus: f32| {
            if text.is_empty() || !text.chars().all(is_han) {
                return;
            }
            if is_public_noise_interjection(text) || is_sentence_final_modal_tail(text) {
                return;
            }
            if text == prev1_clean || (text == eff_prev1.as_ref() && !hit_tri) {
                return;
            }
            let char_len = text.chars().count();
            let len_bonus = if is_all_same_char(text) {
                0.0
            } else {
                NEXT_WORD_BETA_LEN * (char_len.saturating_sub(1).min(3) as f32)
            };
            let is_stop = char_len == 1 && NEXT_WORD_STOPWORDS.contains(&text);
            let stop_pen = if is_stop && !hit_tri {
                NEXT_WORD_GAMMA_STOP
            } else {
                0.0
            };
            let tri_bonus = if hit_tri { NEXT_WORD_BETA_TRI } else { 0.0 };
            let score =
                lp - NEXT_WORD_LAMBDA_PMI * uni + tri_bonus + extra_bonus + len_bonus - stop_pen;
            if !score.is_finite() {
                return;
            }
            if let Some((best, best_tri)) = by_text.get_mut(text) {
                if score > *best {
                    *best = score;
                }
                *best_tri |= hit_tri;
            } else {
                by_text.insert(text.to_owned(), (score, hit_tri));
            }
        };
        let mut consider_word = |w3: u32, lp: f32, hit_tri: bool| {
            if w3 < 4 {
                return;
            }
            let Some(text) = self.word_str(w3) else {
                return;
            };
            let uni = self.word_uni_ln(w3).unwrap_or(-14.0);
            consider_entry(text, uni, lp, hit_tri, 0.0);
        };

        // Path 1: Word 3-gram bucket (w1, w2, *).
        let mut tri_char_stubs: Vec<(char, f32)> = Vec::new();
        if let (Some(id1), Some(id2)) = (w1, w2) {
            let (lo0, hi0) = self.word_bucket_range(self.wtri_dir, id1, self.wtri_cnt);
            let mut lo = lo0;
            let mut hi = hi0;
            let stride = if self.word_id_v2 { 10_usize } else { 6_usize };
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let p = self.wtri_recs + mid * stride;
                let mid_k2 = if self.word_id_v2 {
                    u32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]])
                } else {
                    u32::from(u16::from_le_bytes([data[p], data[p + 1]]))
                };
                if mid_k2 < id2 {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            let mut idx = lo;
            while idx < hi0 && (idx - lo) < NEXT_WORD_MAX_WBI_SCAN {
                let p = self.wtri_recs + idx * stride;
                let (mid_k2, w3, pq) = if self.word_id_v2 {
                    (
                        u32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]),
                        u32::from_le_bytes([data[p + 4], data[p + 5], data[p + 6], data[p + 7]]),
                        u16::from_le_bytes([data[p + 8], data[p + 9]]),
                    )
                } else {
                    (
                        u32::from(u16::from_le_bytes([data[p], data[p + 1]])),
                        u32::from(u16::from_le_bytes([data[p + 2], data[p + 3]])),
                        u16::from_le_bytes([data[p + 4], data[p + 5]]),
                    )
                };
                if mid_k2 != id2 {
                    break;
                }
                let tri_lp = dequantize_ln(pq);
                consider_word(w3, tri_lp, true);
                if eff_prev1.chars().count() >= 2
                    && let Some(w3_text) = self.word_str(w3)
                {
                    let mut chars = w3_text.chars();
                    if let (Some(ch), None) = (chars.next(), chars.next())
                        && is_han(ch)
                    {
                        tri_char_stubs.push((ch, tri_lp));
                    }
                }
                idx += 1;
            }
        }

        // Path 2: Word 2-gram bucket (w2, *).
        if let Some(id2) = w2 {
            let (lo, hi) = self.word_bucket_range(self.wbi_dir, id2, self.wbi_cnt);
            let end = hi.min(lo.saturating_add(NEXT_WORD_MAX_WBI_SCAN));
            let stride = if self.word_id_v2 { 8_usize } else { 6_usize };
            for idx in lo..end {
                let p = self.wbi_recs + idx * stride;
                let (w3, pq) = if self.word_id_v2 {
                    (
                        u32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]),
                        u16::from_le_bytes([data[p + 4], data[p + 5]]),
                    )
                } else {
                    (
                        u32::from(u16::from_le_bytes([data[p], data[p + 1]])),
                        u16::from_le_bytes([data[p + 2], data[p + 3]]),
                    )
                };
                consider_word(w3, dequantize_ln(pq), false);
            }
        }

        // Expand 1-char trigram stubs via `prefix_sorted_ids` (`("中华", "人民") + "共" -> "共和国"`).
        if !tri_char_stubs.is_empty() {
            let base_bytes_len = eff_prev1.len();
            for (ch_stub, tri_lp) in tri_char_stubs {
                let mut ext_pref = String::with_capacity(base_bytes_len + ch_stub.len_utf8());
                ext_pref.push_str(eff_prev1.as_ref());
                ext_pref.push(ch_stub);
                let ext_bytes = ext_pref.as_bytes();
                let start = self.prefix_sorted_ids.partition_point(|&id| {
                    self.word_str(id)
                        .is_some_and(|w| w.as_bytes() < ext_bytes)
                });
                for &wid in &self.prefix_sorted_ids[start..] {
                    let Some(full) = self.word_str(wid) else {
                        break;
                    };
                    if !full.as_bytes().starts_with(ext_bytes) {
                        break;
                    }
                    let rem = &full[base_bytes_len..];
                    let rem_chars = rem.chars().count();
                    if !(2..=4).contains(&rem_chars)
                        || is_sentence_final_modal_tail(rem)
                        || is_public_noise_interjection(rem)
                        || is_all_same_char(rem)
                    {
                        continue;
                    }
                    let Some(rem_id) = self.lookup_word(rem) else {
                        continue;
                    };
                    let uni_rem = self.word_uni_ln(rem_id).unwrap_or(-15.0);
                    consider_entry(rem, uni_rem, (tri_lp - 0.50).clamp(-4.5, -0.30), true, 0.0);
                }
            }
        }

        // Path 2.5: Prefix-completion recall on mapped word_vocab (`不好 -> 意思`, `人民共和国 -> 共和国`).
        let mut prefix_queries: [&str; 2] = [prev1_clean, ""];
        let mut prefix_query_count = 1_usize;
        if eff_prev1.as_ref() != prev1_clean {
            prefix_queries[1] = eff_prev1.as_ref();
            prefix_query_count = 2;
        }
        for q_pref in prefix_queries.into_iter().take(prefix_query_count) {
            if q_pref.chars().count() < 2 || is_sentence_final_modal_tail(q_pref) {
                continue;
            }
            let uni_pref = self
                .lookup_word(q_pref)
                .and_then(|id| self.word_uni_ln(id))
                .unwrap_or(-11.5);
            let q_bytes = q_pref.as_bytes();
            let start = self.prefix_sorted_ids.partition_point(|&id| {
                self.word_str(id)
                    .is_some_and(|w| w.as_bytes() < q_bytes)
            });
            let mut with_freq: Vec<(f32, f32, &str)> = Vec::new();
            let mut zero_freq: Vec<(f32, &str)> = Vec::new();
            for &wid in &self.prefix_sorted_ids[start..] {
                let Some(full) = self.word_str(wid) else {
                    break;
                };
                if !full.as_bytes().starts_with(q_bytes) {
                    break;
                }
                let rem = &full[q_bytes.len()..];
                let rem_chars = rem.chars().count();
                if !(1..=4).contains(&rem_chars)
                    || NEXT_WORD_STOPWORDS.contains(&rem)
                    || is_sentence_final_modal_tail(rem)
                    || is_public_noise_interjection(rem)
                    || is_all_same_char(rem)
                {
                    continue;
                }
                let uni_full = self.word_uni_ln(wid).unwrap_or(-18.0);
                let rem_id = self.lookup_word(rem);
                if rem_chars > 1 && rem_id.is_none() {
                    continue;
                }
                let uni_rem = rem_id
                    .and_then(|id| self.word_uni_ln(id))
                    .unwrap_or(-15.0);
                if uni_full > -18.0 {
                    with_freq.push((uni_full, uni_rem, rem));
                } else if rem_chars >= 2 {
                    zero_freq.push((uni_rem, rem));
                }
            }
            with_freq.sort_unstable_by(|a, b| {
                b.0.total_cmp(&a.0)
                    .then_with(|| b.1.total_cmp(&a.1))
                    .then_with(|| a.2.cmp(b.2))
            });
            for (uni_full, uni_rem, rem) in with_freq.into_iter().take(12) {
                let cond_lp = (uni_full - uni_pref).clamp(-5.8, -0.25);
                consider_entry(rem, uni_rem, cond_lp, false, NEXT_WORD_BETA_PREFIX);
            }
            zero_freq.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
            for (uni_rem, rem) in zero_freq.into_iter().take(16) {
                consider_entry(rem, uni_rem, -2.6, false, NEXT_WORD_BETA_PREFIX);
            }
        }

        let mut results: Vec<NextWordCandidate> = by_text
            .into_iter()
            .map(|(text, (score, hit_trigram))| NextWordCandidate {
                text,
                score,
                hit_trigram,
                char_fallback: false,
            })
            .collect();

        // Path 3: OOV / sparse char-level fallback using trailing characters of prev1.
        if w2.is_none() && results.len() < limit {
            let mut rev_chars = prev1_clean.chars().rev();
            let c2 = rev_chars.next().and_then(|c| self.lookup_char(c));
            let c1 = rev_chars
                .next()
                .or_else(|| prev2_clean.and_then(|p| p.chars().next_back()))
                .and_then(|c| self.lookup_char(c));
            let existing: std::collections::HashSet<String> =
                results.iter().map(|r| r.text.clone()).collect();
            let mut by_char: std::collections::HashMap<u16, (f32, bool)> =
                std::collections::HashMap::new();
            let mut consider_char = |c3: u16, lp: f32, hit_tri: bool| {
                if c3 < 4 {
                    return;
                }
                let Some(ch) = self.char_at(c3) else {
                    return;
                };
                if !is_han(ch) {
                    return;
                }
                let mut buf = [0_u8; 4];
                let s: &str = ch.encode_utf8(&mut buf);
                if existing.contains(s)
                    || (s == prev1_clean && !hit_tri)
                    || is_sentence_final_modal_tail(s)
                {
                    return;
                }
                let uni = self.char_uni_ln(c3).unwrap_or(-14.0);
                let stop_pen = if NEXT_WORD_STOPWORDS.contains(&s) && !hit_tri {
                    NEXT_WORD_GAMMA_STOP
                } else {
                    0.0
                };
                let tri_bonus = if hit_tri { NEXT_WORD_BETA_TRI * 0.5 } else { 0.0 };
                let score = lp - NEXT_WORD_LAMBDA_PMI * uni + tri_bonus
                    - stop_pen
                    - NEXT_WORD_CHAR_FALLBACK_PENALTY;
                if !score.is_finite() {
                    return;
                }
                by_char
                    .entry(c3)
                    .and_modify(|(best, best_tri)| {
                        if score > *best {
                            *best = score;
                        }
                        *best_tri |= hit_tri;
                    })
                    .or_insert((score, hit_tri));
            };

            if let (Some(id1), Some(id2)) = (c1, c2) {
                let (lo0, hi0) = self.bucket_range(self.ctri_dir, id1, self.ctri_cnt);
                let mut lo = lo0;
                let mut hi = hi0;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let p = self.ctri_recs + mid * 6;
                    let mid_k2 = u16::from_le_bytes([data[p], data[p + 1]]);
                    if mid_k2 < id2 {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                let mut idx = lo;
                while idx < hi0 && (idx - lo) < NEXT_WORD_MAX_CBI_SCAN {
                    let p = self.ctri_recs + idx * 6;
                    let mid_k2 = u16::from_le_bytes([data[p], data[p + 1]]);
                    if mid_k2 != id2 {
                        break;
                    }
                    let c3 = u16::from_le_bytes([data[p + 2], data[p + 3]]);
                    let pq = u16::from_le_bytes([data[p + 4], data[p + 5]]);
                    consider_char(c3, dequantize_ln(pq), true);
                    idx += 1;
                }
            }
            if let Some(id2) = c2 {
                let (lo, hi) = self.bucket_range(self.cbi_dir, id2, self.cbi_cnt);
                let end = hi.min(lo.saturating_add(NEXT_WORD_MAX_CBI_SCAN));
                for idx in lo..end {
                    let p = self.cbi_recs + idx * 6;
                    let c3 = u16::from_le_bytes([data[p], data[p + 1]]);
                    let pq = u16::from_le_bytes([data[p + 2], data[p + 3]]);
                    consider_char(c3, dequantize_ln(pq), false);
                }
            }

            for (id, (score, hit_trigram)) in by_char {
                if let Some(ch) = self.char_at(id) {
                    results.push(NextWordCandidate {
                        text: ch.to_string(),
                        score,
                        hit_trigram,
                        char_fallback: true,
                    });
                }
            }
        }

        results.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.text.cmp(&b.text))
        });
        results.truncate(limit);
        results
    }

    fn bucket_range(&self, dir_off: usize, bucket: u16, max_cnt: usize) -> (usize, usize) {
        self.word_bucket_range(dir_off, u32::from(bucket), max_cnt)
    }

    fn word_bucket_range(&self, dir_off: usize, bucket: u32, max_cnt: usize) -> (usize, usize) {
        let data = self.storage.bytes();
        let off = dir_off + (bucket as usize) * 4;
        let Some(slice) = data.get(off..off + 8) else {
            return (0, 0);
        };
        let s = u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]) as usize;
        let e = u32::from_le_bytes([slice[4], slice[5], slice[6], slice[7]]) as usize;
        if s > e || e > max_cnt {
            return (0, 0);
        }
        (s, e)
    }

    fn lookup_word_bigram(&self, k1: u32, k2: u32) -> Option<(f32, f32)> {
        if !self.word_id_v2 {
            let k1_16 = u16::try_from(k1).ok()?;
            let k2_16 = u16::try_from(k2).ok()?;
            return self.lookup_bigram(self.wbi_dir, self.wbi_recs, self.wbi_cnt, k1_16, k2_16);
        }
        let data = self.storage.bytes();
        let (lo0, hi0) = self.word_bucket_range(self.wbi_dir, k1, self.wbi_cnt);
        let mut lo = lo0;
        let mut hi = hi0;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let p = self.wbi_recs + mid * 8;
            let mid_k2 = u32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]);
            match mid_k2.cmp(&k2) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let pq = u16::from_le_bytes([data[p + 4], data[p + 5]]);
                    let boq = u16::from_le_bytes([data[p + 6], data[p + 7]]);
                    return Some((dequantize_ln(pq), dequantize_ln(boq)));
                }
            }
        }
        None
    }

    fn lookup_word_trigram(&self, k1: u32, k2: u32, k3: u32) -> Option<f32> {
        if !self.word_id_v2 {
            let k1_16 = u16::try_from(k1).ok()?;
            let k2_16 = u16::try_from(k2).ok()?;
            let k3_16 = u16::try_from(k3).ok()?;
            return self.lookup_trigram(
                self.wtri_dir,
                self.wtri_recs,
                self.wtri_cnt,
                k1_16,
                k2_16,
                k3_16,
            );
        }
        let data = self.storage.bytes();
        let (lo0, hi0) = self.word_bucket_range(self.wtri_dir, k1, self.wtri_cnt);
        let target = (u64::from(k2) << 32) | u64::from(k3);
        let mut lo = lo0;
        let mut hi = hi0;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let p = self.wtri_recs + mid * 10;
            let mid_k2 = u32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]);
            let mid_k3 = u32::from_le_bytes([data[p + 4], data[p + 5], data[p + 6], data[p + 7]]);
            let packed = (u64::from(mid_k2) << 32) | u64::from(mid_k3);
            match packed.cmp(&target) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let pq = u16::from_le_bytes([data[p + 8], data[p + 9]]);
                    return Some(dequantize_ln(pq));
                }
            }
        }
        None
    }

    fn lookup_bigram(
        &self,
        dir_off: usize,
        recs_off: usize,
        max_cnt: usize,
        k1: u16,
        k2: u16,
    ) -> Option<(f32, f32)> {
        let data = self.storage.bytes();
        let (lo0, hi0) = self.bucket_range(dir_off, k1, max_cnt);
        let mut lo = lo0;
        let mut hi = hi0;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let p = recs_off + mid * 6;
            let mid_k2 = u16::from_le_bytes([data[p], data[p + 1]]);
            match mid_k2.cmp(&k2) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let pq = u16::from_le_bytes([data[p + 2], data[p + 3]]);
                    let boq = u16::from_le_bytes([data[p + 4], data[p + 5]]);
                    return Some((dequantize_ln(pq), dequantize_ln(boq)));
                }
            }
        }
        None
    }

    fn lookup_trigram(
        &self,
        dir_off: usize,
        recs_off: usize,
        max_cnt: usize,
        k1: u16,
        k2: u16,
        k3: u16,
    ) -> Option<f32> {
        let data = self.storage.bytes();
        let (lo0, hi0) = self.bucket_range(dir_off, k1, max_cnt);
        let target = (u32::from(k2) << 16) | u32::from(k3);
        let mut lo = lo0;
        let mut hi = hi0;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let p = recs_off + mid * 6;
            let mid_k2 = u16::from_le_bytes([data[p], data[p + 1]]);
            let mid_k3 = u16::from_le_bytes([data[p + 2], data[p + 3]]);
            let packed = (u32::from(mid_k2) << 16) | u32::from(mid_k3);
            match packed.cmp(&target) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let pq = u16::from_le_bytes([data[p + 4], data[p + 5]]);
                    return Some(dequantize_ln(pq));
                }
            }
        }
        None
    }

    /// Computes interpolated MKN word log-probability `ln P(w3 | w1, w2)`.
    pub fn word_log_prob(&self, w1: Option<u32>, w2: u32, w3: u32) -> f32 {
        if w3 == WORD_UNK_ID {
            return -14.0;
        }
        if let Some(prev2) = w1
            && (prev2 as usize) < self.word_vocab_size
        {
            if let Some(lp) = self.lookup_word_trigram(prev2, w2, w3) {
                return lp;
            }
            if let Some((_, bo2)) = self.lookup_word_bigram(prev2, w2) {
                return bo2 + self.word_bigram_log_prob(w2, w3);
            }
        }
        self.word_bigram_log_prob(w2, w3)
    }

    fn word_bigram_log_prob(&self, w2: u32, w3: u32) -> f32 {
        if (w2 as usize) < self.word_vocab_size
            && let Some((lp, _)) = self.lookup_word_bigram(w2, w3)
        {
            return lp;
        }
        let bo1 = self.word_uni_bo(w2).unwrap_or(0.0);
        let uni = self.word_uni_ln(w3).unwrap_or(-14.0);
        bo1 + uni
    }

    /// Computes interpolated MKN char log-probability `ln P(c3 | c1, c2)`.
    pub fn char_log_prob(&self, c1: u16, c2: u16, c3: u16) -> f32 {
        if c3 == UNK_ID {
            return -14.0;
        }
        if usize::from(c1) < self.char_vocab_size
            && let Some(lp) =
                self.lookup_trigram(self.ctri_dir, self.ctri_recs, self.ctri_cnt, c1, c2, c3)
        {
            return lp;
        }
        let bo2 = if usize::from(c1) < self.char_vocab_size {
            self.lookup_bigram(self.cbi_dir, self.cbi_recs, self.cbi_cnt, c1, c2)
                .map_or(0.0, |(_, bo)| bo)
        } else {
            0.0
        };
        let bi_or_uni = if usize::from(c2) < self.char_vocab_size
            && let Some((lp, _)) =
                self.lookup_bigram(self.cbi_dir, self.cbi_recs, self.cbi_cnt, c2, c3)
        {
            lp
        } else {
            let bo1 = self.char_uni_bo(c2).unwrap_or(0.0);
            let uni = self.char_uni_ln(c3).unwrap_or(-14.0);
            bo1 + uni
        };
        bo2 + bi_or_uni
    }

    /// Computes pure MKN character bigram log-probability `ln P(next | prev)` without prepending
    /// `<BOS>` trigram/backoff context. Returns `None` when either character is out of vocabulary.
    #[must_use]
    pub fn char_bigram_log_prob(&self, prev: char, next: char) -> Option<f32> {
        let c2 = self.lookup_char(prev)?;
        let c3 = self.lookup_char(next)?;
        if c2 == UNK_ID || c3 == UNK_ID {
            return None;
        }
        if usize::from(c2) < self.char_vocab_size
            && let Some((lp, _)) =
                self.lookup_bigram(self.cbi_dir, self.cbi_recs, self.cbi_cnt, c2, c3)
        {
            return Some(lp);
        }
        let bo1 = self.char_uni_bo(c2).unwrap_or(0.0);
        let uni = self.char_uni_ln(c3).unwrap_or(-14.0);
        Some(bo1 + uni)
    }

    /// Forward max-match tokenizer over UTF-8 text slices with zero intermediate String allocs.
    pub fn tokenize_words(&self, text: &str) -> Vec<u32> {
        let mut ids = Vec::with_capacity(8);
        let mut offset = 0_usize;
        while offset < text.len() {
            let rem = &text[offset..];
            // Collect up to max_word_chars character boundary end offsets on stack
            let mut ends = [0_usize; 16];
            let cap = self.max_word_chars.min(ends.len());
            let mut count = 0_usize;
            for (idx, ch) in rem.char_indices() {
                ends[count] = idx + ch.len_utf8();
                count += 1;
                if count == cap {
                    break;
                }
            }
            let mut matched = None;
            for l in (2..=count).rev() {
                let end_byte = ends[l - 1];
                if let Some(id) = self.lookup_word(&rem[..end_byte]) {
                    matched = Some((id, end_byte));
                    break;
                }
            }
            if let Some((id, adv)) = matched {
                ids.push(id);
                offset += adv;
            } else {
                let first_len = ends[0];
                ids.push(self.word_id(&rem[..first_len]));
                offset += first_len;
            }
        }
        ids
    }

    fn boundary_char_pmi(&self, prev2: Option<&str>, prev1: &str, next_text: &str) -> f32 {
        let Some(first_next) = next_text.chars().next() else {
            return 0.0;
        };
        let mut prev1_chars = prev1.chars().rev();
        let c2_char = prev1_chars.next();
        let c1_char = prev1_chars.next();
        let c2 = c2_char.map_or(BOS_ID, |c| self.char_id(c));
        let c1 = if let Some(ch) = c1_char {
            self.char_id(ch)
        } else if let Some(b_ch) = c2_char
            && is_han(b_ch)
            && !is_boundary_pmi_function_char(b_ch)
            && let Some(p2) = prev2.filter(|&p| p != "<s>")
            && let Some(a_ch) = single_char(p2)
            && is_han(a_ch)
            && !is_boundary_pmi_function_char(a_ch)
        {
            let mut joined = [0_u8; 8];
            let a_len = a_ch.encode_utf8(&mut joined).len();
            let b_len = b_ch.encode_utf8(&mut joined[a_len..]).len();
            let joined_str = std::str::from_utf8(&joined[..a_len + b_len]).unwrap_or("");
            if self.lookup_word(joined_str).is_some() {
                let id = self.char_id(a_ch);
                if id == UNK_ID { BOS_ID } else { id }
            } else {
                BOS_ID
            }
        } else {
            BOS_ID
        };
        let c3 = self.char_id(first_next);
        let cond = self.char_log_prob(c1, c2, c3);
        let uni = self.char_uni_ln(c3).unwrap_or(-14.0);
        (cond - uni).clamp(-4.0, 4.0)
    }

    /// Detects an unattested boundary where multi-char word `u` has a tightly locked final character
    /// followed by a single character `v_char` without word-bigram or char-trigram support.
    #[must_use]
    pub fn unattested_locked_boundary_stats(
        &self,
        prev_char_before_u: Option<char>,
        u: &str,
        v_char: char,
    ) -> Option<(f32, f32)> {
        let u_chars: Vec<char> = u.chars().collect();
        if u_chars.len() < 2 {
            return None;
        }
        let a = u_chars[u_chars.len() - 2];
        let b = u_chars[u_chars.len() - 1];
        let c = v_char;
        let ca = self.char_id(a);
        let cb = self.char_id(b);
        let cc = self.char_id(c);
        if ca == UNK_ID || cb == UNK_ID || cc == UNK_ID {
            return None;
        }
        let mut v_buf = [0_u8; 4];
        let v_str = c.encode_utf8(&mut v_buf);
        if let (Some(wu), Some(wv)) = (self.lookup_word(u), self.lookup_word(v_str))
            && (wu as usize) < self.word_vocab_size
            && self.lookup_word_bigram(wu, wv).is_some()
        {
            return None;
        }
        if usize::from(ca) < self.char_vocab_size
            && self
                .lookup_trigram(self.ctri_dir, self.ctri_recs, self.ctri_cnt, ca, cb, cc)
                .is_some()
        {
            return None;
        }
        let c_before_a = if u_chars.len() >= 3 {
            self.char_id(u_chars[u_chars.len() - 3])
        } else {
            prev_char_before_u.map_or(BOS_ID, |ch| {
                let id = self.char_id(ch);
                if id == UNK_ID { BOS_ID } else { id }
            })
        };
        let intra_lp = self.char_log_prob(c_before_a, ca, cb);
        if intra_lp <= -0.25 {
            return None;
        }
        let bigram_theft = if usize::from(cb) < self.char_vocab_size
            && let Some((bi_lp, _)) =
                self.lookup_bigram(self.cbi_dir, self.cbi_recs, self.cbi_cnt, cb, cc)
        {
            let uni_c = self.char_uni_ln(cc).unwrap_or(-14.0);
            (bi_lp - uni_c).max(0.0)
        } else {
            0.0
        };
        Some((intra_lp, bigram_theft))
    }

    /// Measures how strongly two high-frequency single-character words `(u_ch, v_ch)` repel each
    /// other when competing against an attested 2-syllable dictionary word on the same span.
    /// Returns `0.0` whenever `(u_ch, v_ch)` has an attested word bigram with `PMI >= -1.2`,
    /// whenever characters are below frequency cutoffs
    /// (`uni_u < -8.5 || uni_v < -7.5 || uni_u + uni_v < -15.5`),
    /// or whenever char-bigram `PMI >= -1.2`.
    #[must_use]
    pub fn repelling_singleton_pair_deficit(&self, u_ch: char, v_ch: char) -> f32 {
        let cu = self.char_id(u_ch);
        let cv = self.char_id(v_ch);
        if cu == UNK_ID || cv == UNK_ID {
            return 0.0;
        }
        let (Some(uni_u), Some(uni_v)) = (self.char_uni_ln(cu), self.char_uni_ln(cv)) else {
            return 0.0;
        };
        if uni_u < -8.5 || uni_v < -7.5 || uni_u + uni_v < -15.5 {
            return 0.0;
        }
        let mut u_buf = [0_u8; 4];
        let mut v_buf = [0_u8; 4];
        let u_str = u_ch.encode_utf8(&mut u_buf);
        let v_str = v_ch.encode_utf8(&mut v_buf);
        if let (Some(wu), Some(wv)) = (self.lookup_word(u_str), self.lookup_word(v_str))
            && (wu as usize) < self.word_vocab_size
            && let Some((w_lp, _)) = self.lookup_word_bigram(wu, wv)
        {
            let w_uni_v = self.word_uni_ln(wv).unwrap_or(-12.0);
            if w_lp - w_uni_v >= -1.2 {
                return 0.0;
            }
        }
        let c_pmi = if usize::from(cu) < self.char_vocab_size
            && let Some((bi_lp, _)) =
                self.lookup_bigram(self.cbi_dir, self.cbi_recs, self.cbi_cnt, cu, cv)
        {
            bi_lp - uni_v
        } else {
            (self.char_uni_bo(cu).unwrap_or(0.0) - 2.2).min(-1.8)
        };
        if c_pmi >= -1.2 {
            return 0.0;
        }
        ((-0.6 - c_pmi) * 1.80).clamp(0.0, 5.0)
    }

    fn trailing_han_slice(history: &str, limit: usize) -> &str {
        let mut start = history.len();
        for (taken, (idx, ch)) in history.char_indices().rev().enumerate() {
            if !is_han(ch) || taken >= limit {
                break;
            }
            start = idx;
        }
        &history[start..]
    }

    /// Precomputes `(c1, c2)` char MKN state from trailing Han clause in `history`.
    pub fn char_context_state(&self, history: &str) -> (u16, u16) {
        let clause = Self::trailing_han_slice(history, 4);
        let mut rev = clause.chars().rev();
        let c2 = rev.next().map_or(BOS_ID, |c| self.char_id(c));
        let c1 = rev.next().map_or(BOS_ID, |c| self.char_id(c));
        (c1, c2)
    }

    /// Precomputes `(w1, w2)` word MKN state from trailing Han clause in `history`.
    pub fn word_context_state(&self, history: &str) -> (Option<u32>, u32) {
        let clause = Self::trailing_han_slice(history, 24);
        if clause.is_empty() {
            return (Some(WORD_BOS_ID), WORD_BOS_ID);
        }
        let hist_words = self.tokenize_words(clause);
        let w1 = hist_words
            .len()
            .checked_sub(2)
            .and_then(|i| hist_words.get(i))
            .copied()
            .or(Some(WORD_BOS_ID));
        let w2 = hist_words.last().copied().unwrap_or(WORD_BOS_ID);
        (w1, w2)
    }

    /// Fast char continuation score using precomputed `(c1, c2)` state.
    pub fn score_char_with_state(&self, mut c1: u16, mut c2: u16, text: &str) -> (f32, bool) {
        if text.is_empty() {
            return (-16.0, true);
        }
        let mut char_lp = 0.0_f32;
        let mut unknown_chars = false;
        for ch in text.chars() {
            let c3 = self.char_id(ch);
            if c3 == UNK_ID {
                unknown_chars = true;
                char_lp += -16.0;
            } else {
                char_lp += self.char_log_prob(c1, c2, c3);
            }
            c1 = c2;
            c2 = c3;
        }
        (char_lp, unknown_chars)
    }

    fn direct_word_log_prob(&self, w1: Option<u32>, w2: u32, w3: u32) -> Option<f32> {
        if w3 == WORD_UNK_ID || (w2 as usize) >= self.word_vocab_size {
            return None;
        }
        if let Some(prev2) = w1
            && (prev2 as usize) < self.word_vocab_size
            && let Some(lp) = self.lookup_word_trigram(prev2, w2, w3)
        {
            return Some(lp);
        }
        self.lookup_word_bigram(w2, w3).map(|(lp, _)| lp)
    }

    /// Fast word-collocation PMI using precomputed `(w1, w2)` state.
    pub fn score_word_pmi_with_state(
        &self,
        mut w1: Option<u32>,
        mut w2: u32,
        terms: &[String],
    ) -> f32 {
        if terms.is_empty() {
            return 0.0;
        }
        let mut pmi = 0.0_f32;
        for term in terms {
            if let Some(id) = self.lookup_word(term.as_str()) {
                if w2 != WORD_BOS_ID
                    && w2 != WORD_UNK_ID
                    && id != WORD_UNK_ID
                    && let Some(cond) = self.direct_word_log_prob(w1, w2, id)
                {
                    let uni = self.word_uni_ln(id).unwrap_or(-12.0);
                    pmi += (cond - uni).clamp(-2.0, 4.5);
                }
                w1 = Some(w2);
                w2 = id;
            } else {
                for w3 in self.tokenize_words(term) {
                    if w2 != WORD_BOS_ID
                        && w2 != WORD_UNK_ID
                        && w3 != WORD_UNK_ID
                        && let Some(cond) = self.direct_word_log_prob(w1, w2, w3)
                    {
                        let uni = self.word_uni_ln(w3).unwrap_or(-12.0);
                        pmi += (cond - uni).clamp(-2.0, 4.5);
                    }
                    w1 = Some(w2);
                    w2 = w3;
                }
            }
        }
        pmi
    }

    /// Cross-term word-collocation PMI for T9 scoring that closes two PMI-farming exploits without
    /// altering 26-key `score_word_pmi_with_state`:
    /// 1. When an OOV dictionary term (e.g. `"发端于"`, `"一贯道"`, `"薄雾"`, `"重案"`) is split via
    ///    `tokenize_words`, ONLY the first sub-token crosses the boundary from the previous term;
    ///    intra-term sub-token transitions never earn free PMI.
    /// 2. At any term index `i` flagged in `suppress_positive_at` (where `terms[i-1] + terms[i]`
    ///    is already an attested lexicon word, e.g. `"暗" | "物质"` splitting `"暗物质"`), positive
    ///    boundary PMI is clamped to `0.0` so splitting a word never farms collocation bonuses.
    pub fn score_word_pmi_cross_term_with_state(
        &self,
        mut w1: Option<u32>,
        mut w2: u32,
        terms: &[String],
        suppress_positive_at: &[bool],
    ) -> f32 {
        if terms.is_empty() {
            return 0.0;
        }
        let mut pmi = 0.0_f32;
        for (term_idx, term) in terms.iter().enumerate() {
            let suppress_pos = suppress_positive_at.get(term_idx).copied().unwrap_or(false);
            if let Some(id) = self.lookup_word(term.as_str()) {
                if w2 != WORD_BOS_ID
                    && w2 != WORD_UNK_ID
                    && id != WORD_UNK_ID
                    && let Some(cond) = self.direct_word_log_prob(w1, w2, id)
                {
                    let uni = self.word_uni_ln(id).unwrap_or(-12.0);
                    let mut delta = (cond - uni).clamp(-2.0, 4.5);
                    if suppress_pos && delta > 0.0 {
                        delta = 0.0;
                    }
                    pmi += delta;
                }
                w1 = Some(w2);
                w2 = id;
            } else {
                for (sub_idx, w3) in self.tokenize_words(term).into_iter().enumerate() {
                    if sub_idx == 0
                        && w2 != WORD_BOS_ID
                        && w2 != WORD_UNK_ID
                        && w3 != WORD_UNK_ID
                        && let Some(cond) = self.direct_word_log_prob(w1, w2, w3)
                    {
                        let uni = self.word_uni_ln(w3).unwrap_or(-12.0);
                        let mut delta = (cond - uni).clamp(-2.0, 4.5);
                        if suppress_pos && delta > 0.0 {
                            delta = 0.0;
                        }
                        pmi += delta;
                    }
                    w1 = Some(w2);
                    w2 = w3;
                }
            }
        }
        pmi
    }

    /// Character-level MKN 3-gram continuation score after trailing Han clause in `history`,
    /// returning `(log_probability, unknown_characters)` without word-count bias.
    pub fn char_continuation_score(&self, history: &str, text: &str) -> (f32, bool) {
        let (c1, c2) = self.char_context_state(history);
        self.score_char_with_state(c1, c2, text)
    }

    /// Returns `true` when the char table contains an explicit `<eos>` (`'\x02'`) closure token.
    #[must_use]
    pub fn has_char_eos(&self) -> bool {
        self.lookup_char('\x02').is_some()
    }

    /// Returns `true` when the word table contains an explicit `</s>` / `<eos>` closure token.
    #[must_use]
    pub fn has_word_eos(&self) -> bool {
        self.lookup_word("</s>")
            .or_else(|| self.lookup_word("<eos>"))
            .is_some()
    }

    /// Character-level right-boundary closure log-probability `ln P(<eos> | text)` when compiled
    /// with `<eos>` (`'\x02'`) transitions, or `None` on legacy `CNIMELM1` binaries or empty/non-Han text.
    #[must_use]
    pub fn char_eos_log_prob(&self, text: &str) -> Option<f32> {
        let eos_id = self.lookup_char('\x02')?;
        let clause = Self::trailing_han_slice(text, 4);
        if clause.is_empty() {
            return None;
        }
        let (c1, c2) = self.char_context_state(clause);
        Some(self.char_log_prob(c1, c2, eos_id))
    }

    /// Word-level right-boundary closure log-probability `ln P(</s> | terms)` when compiled
    /// with `</s>` / `<eos>` transitions, or `None` on legacy `CNIMELM1` binaries or empty terms.
    #[must_use]
    pub fn word_eos_log_prob(&self, terms: &[String]) -> Option<f32> {
        let eos_id = self
            .lookup_word("</s>")
            .or_else(|| self.lookup_word("<eos>"))?;
        let mut w1 = Some(WORD_BOS_ID);
        let mut w2 = WORD_BOS_ID;
        let mut saw_token = false;
        for term in terms {
            if let Some(id) = self.lookup_word(term.as_str()) {
                w1 = Some(w2);
                w2 = id;
                saw_token = true;
            } else {
                for id in self.tokenize_words(term) {
                    w1 = Some(w2);
                    w2 = id;
                    saw_token = true;
                }
            }
        }
        if !saw_token {
            return None;
        }
        Some(self.word_log_prob(w1, w2, eos_id))
    }

    /// Word-level MKN 3-gram continuation log-probability `ln P_word(word | history)` for a single
    /// segmented word token `word`, or `None` when `word` is absent from the word vocabulary.
    pub fn single_word_continuation_log_prob(&self, history: &str, word: &str) -> Option<f32> {
        let id = self.lookup_word(word)?;
        if id == WORD_UNK_ID {
            return None;
        }
        let (w1, w2) = self.word_context_state(history);
        Some(self.word_log_prob(w1, w2, id))
    }

    /// Word-level unigram log-probability `ln P_word(word)` for a standalone token, or `None`
    /// when `word` is absent from the word vocabulary.
    pub fn single_word_unigram_log_prob(&self, word: &str) -> Option<f32> {
        let id = self.lookup_word(word)?;
        if id == WORD_UNK_ID {
            return None;
        }
        self.word_uni_ln(id)
    }

    /// Character-level unigram log-probability `ln P(ch)`, or `None` when `ch` is OOV.
    #[must_use]
    pub fn char_unigram_log_prob(&self, ch: char) -> Option<f32> {
        let id = self.char_id(ch);
        if id == UNK_ID {
            return None;
        }
        self.char_uni_ln(id)
    }

    /// Returns `true` when `(c_prev, c_last)` is a tightly locked bound character pair
    /// (`ln P(c_last | BOS, c_prev) > -0.20`), such as bound disyllabic morphemes (`尴尬/葡萄/刹那`),
    /// so cross-commit bridging must not split `c_last` away on its own.
    #[must_use]
    pub fn is_locked_char_pair(&self, c_prev: char, c_last: char) -> bool {
        let cp = self.char_id(c_prev);
        let cl = self.char_id(c_last);
        if cp == UNK_ID || cl == UNK_ID {
            return false;
        }
        self.char_log_prob(BOS_ID, cp, cl) > -0.20
    }

    /// Reads empirical word- and char-bigram PMI between a single-char word `u` and a following
    /// closed verb pivot `v` (`在/得/着/到/哪儿/这儿/那儿`), taking `max(word_pmi, char_pmi)`
    /// when both are attested to avoid Jieba merged-word negative PMI bias on valid 1+1 splits.
    #[must_use]
    pub fn pair_empirical_pmi(&self, u: &str, v: &str) -> Option<f32> {
        let word_pmi = if let (Some(wu), Some(wv)) = (self.lookup_word(u), self.lookup_word(v))
            && (wu as usize) < self.word_vocab_size
            && wv != WORD_UNK_ID
            && let Some((w_lp, _)) = self.lookup_word_bigram(wu, wv)
        {
            let w_uni_v = self.word_uni_ln(wv).unwrap_or(-12.0);
            Some(w_lp - w_uni_v)
        } else {
            None
        };
        let char_pmi = (|| -> Option<f32> {
            let u_ch = u.chars().next()?;
            let v_ch = v.chars().next()?;
            let cu = self.char_id(u_ch);
            let cv = self.char_id(v_ch);
            if cu == UNK_ID || cv == UNK_ID {
                return None;
            }
            let uni_v = self.char_uni_ln(cv)?;
            if usize::from(cu) < self.char_vocab_size
                && let Some((bi_lp, _)) =
                    self.lookup_bigram(self.cbi_dir, self.cbi_recs, self.cbi_cnt, cu, cv)
            {
                return Some(bi_lp - uni_v);
            }
            None
        })();
        match (word_pmi, char_pmi) {
            (Some(w), Some(c)) => Some(w.max(c)),
            (Some(w), None) => Some(w),
            (None, Some(c)) => Some(c),
            (None, None) => None,
        }
    }

    /// Measures spurious cross-boundary char-bigram backoff excess at a sentence-final
    /// `u(>=2 chars) + v(1 char)` split when `(u, v)` has neither a word bigram nor a char
    /// trigram `(u_penult, u_last, v)`, yet `(u_last, v)` borrows a high-PMI char bigram
    /// (e.g. foreign-transliteration `拉+斯` bleeding across `能拉|斯`).
    #[must_use]
    pub fn unattested_tail_char_bigram_backoff_excess(&self, u: &str, v_ch: char) -> f32 {
        let mut rev = u.chars().rev();
        let (Some(u_last), Some(u_penult)) = (rev.next(), rev.next()) else {
            return 0.0;
        };
        let mut v_buf = [0_u8; 4];
        let v_str: &str = v_ch.encode_utf8(&mut v_buf);
        if let (Some(wu), Some(wv)) = (self.lookup_word(u), self.lookup_word(v_str))
            && (wu as usize) < self.word_vocab_size
            && wv != WORD_UNK_ID
            && self.lookup_word_bigram(wu, wv).is_some()
        {
            return 0.0;
        }
        let c1 = self.char_id(u_penult);
        let c2 = self.char_id(u_last);
        let c3 = self.char_id(v_ch);
        if c2 == UNK_ID || c3 == UNK_ID {
            return 0.0;
        }
        if c1 != UNK_ID
            && usize::from(c1) < self.char_vocab_size
            && self
                .lookup_trigram(self.ctri_dir, self.ctri_recs, self.ctri_cnt, c1, c2, c3)
                .is_some()
        {
            return 0.0;
        }
        if usize::from(c2) < self.char_vocab_size
            && let Some((bi_lp, _)) =
                self.lookup_bigram(self.cbi_dir, self.cbi_recs, self.cbi_cnt, c2, c3)
            && let Some(uni_v) = self.char_uni_ln(c3)
        {
            let pmi = bi_lp - uni_v;
            if pmi > 1.2 {
                return (0.70 * (pmi - 1.0)).clamp(0.0, 4.2);
            }
        }
        0.0
    }

    /// Returns `true` when `(u, v)` is an explicitly attested word bigram in the hybrid LM.
    #[must_use]
    pub fn has_word_bigram(&self, u: &str, v: &str) -> bool {
        let (Some(wu), Some(wv)) = (self.lookup_word(u), self.lookup_word(v)) else {
            return false;
        };
        (wu as usize) < self.word_vocab_size
            && wv != WORD_UNK_ID
            && self.lookup_word_bigram(wu, wv).is_some()
    }

    /// Detects unattested cross-word char-bigram theft across two multi-char words `u | v`
    /// (e.g. `一气 | 体测` borrowing `气 -> 体` from `气体` when neither word bigram `(u, v)` nor
    /// char trigrams `(u_penult, u_last, v_first)` / `(u_last, v_first, v_second)` are attested).
    #[must_use]
    pub fn unattested_cross_word_char_bigram_excess(&self, u: &str, v: &str) -> f32 {
        let mut u_rev = u.chars().rev();
        let (Some(u_last), Some(u_penult)) = (u_rev.next(), u_rev.next()) else {
            return 0.0;
        };
        let mut v_it = v.chars();
        let (Some(v_first), Some(v_second)) = (v_it.next(), v_it.next()) else {
            return 0.0;
        };
        if let (Some(wu), Some(wv)) = (self.lookup_word(u), self.lookup_word(v))
            && (wu as usize) < self.word_vocab_size
            && wv != WORD_UNK_ID
            && self.lookup_word_bigram(wu, wv).is_some()
        {
            return 0.0;
        }
        let c1 = self.char_id(u_penult);
        let c2 = self.char_id(u_last);
        let c3 = self.char_id(v_first);
        let c4 = self.char_id(v_second);
        if c2 == UNK_ID || c3 == UNK_ID {
            return 0.0;
        }
        if c1 != UNK_ID
            && usize::from(c1) < self.char_vocab_size
            && self
                .lookup_trigram(self.ctri_dir, self.ctri_recs, self.ctri_cnt, c1, c2, c3)
                .is_some()
        {
            return 0.0;
        }
        if c4 != UNK_ID
            && usize::from(c2) < self.char_vocab_size
            && self
                .lookup_trigram(self.ctri_dir, self.ctri_recs, self.ctri_cnt, c2, c3, c4)
                .is_some()
        {
            return 0.0;
        }
        if usize::from(c2) < self.char_vocab_size
            && let Some((bi_lp, _)) =
                self.lookup_bigram(self.cbi_dir, self.cbi_recs, self.cbi_cnt, c2, c3)
            && let Some(uni_v) = self.char_uni_ln(c3)
        {
            let pmi = bi_lp - uni_v;
            if pmi > 2.2 {
                return (0.70 * (pmi - 1.5)).clamp(0.0, 3.8);
            }
        }
        0.0
    }

    /// Detects unattested cross-word char-bigram theft across a `1 + (>=2)` word boundary
    /// `u_ch | v` (e.g. `喜欢 | 神 | 色调` borrowing `神 -> 色` from `"神色"` when neither word
    /// bigram `("神", "色调")` nor char trigrams `(prev_char, u_ch, v_first)` /
    /// `(u_ch, v_first, v_second)` are attested). Intended strictly as a soft score offset;
    /// callers must NOT flag candidates as `chimera` from this signal alone.
    #[must_use]
    pub fn unattested_single_into_multi_char_bigram_excess(
        &self,
        prev_char: Option<char>,
        u_ch: char,
        v: &str,
    ) -> f32 {
        if is_boundary_pmi_function_char(u_ch) {
            return 0.0;
        }
        let mut v_it = v.chars();
        let (Some(v_first), Some(v_second)) = (v_it.next(), v_it.next()) else {
            return 0.0;
        };
        let mut u_buf = [0_u8; 4];
        let u_str: &str = u_ch.encode_utf8(&mut u_buf);
        if let (Some(wu), Some(wv)) = (self.lookup_word(u_str), self.lookup_word(v))
            && (wu as usize) < self.word_vocab_size
            && wv != WORD_UNK_ID
            && self.lookup_word_bigram(wu, wv).is_some()
        {
            return 0.0;
        }
        let c1 = prev_char.map_or(UNK_ID, |ch| self.char_id(ch));
        let c2 = self.char_id(u_ch);
        let c3 = self.char_id(v_first);
        let c4 = self.char_id(v_second);
        if c2 == UNK_ID || c3 == UNK_ID {
            return 0.0;
        }
        if c1 != UNK_ID
            && usize::from(c1) < self.char_vocab_size
            && self
                .lookup_trigram(self.ctri_dir, self.ctri_recs, self.ctri_cnt, c1, c2, c3)
                .is_some()
        {
            return 0.0;
        }
        if c4 != UNK_ID
            && usize::from(c2) < self.char_vocab_size
            && self
                .lookup_trigram(self.ctri_dir, self.ctri_recs, self.ctri_cnt, c2, c3, c4)
                .is_some()
        {
            return 0.0;
        }
        if usize::from(c2) < self.char_vocab_size
            && let Some((bi_lp, _)) =
                self.lookup_bigram(self.cbi_dir, self.cbi_recs, self.cbi_cnt, c2, c3)
            && let Some(uni_v) = self.char_uni_ln(c3)
        {
            let pmi = bi_lp - uni_v;
            if pmi > 2.2 {
                return (0.70 * (pmi - 1.5)).clamp(0.0, 3.8);
            }
        }
        0.0
    }

    /// Computes BOS char 3-gram continuation score plus bounded decayed pre-clause delta over
    /// the first two characters of `text` (`alpha` on char 0, `0.5 * alpha` on char 1, each
    /// clamped to `[-1.5, +1.8]` so `alpha = 0.25` caps positive bias at `+0.675 nats`).
    #[must_use]
    pub fn score_char_with_decayed_pre_clause_state(
        &self,
        pre_c1: u16,
        pre_c2: u16,
        alpha: f32,
        text: &str,
    ) -> (f32, bool) {
        if text.is_empty() {
            return (-16.0, true);
        }
        let mut b1 = BOS_ID;
        let mut b2 = BOS_ID;
        let mut char_lp = 0.0_f32;
        let mut unknown_chars = false;
        for (idx, ch) in text.chars().enumerate() {
            let c3 = self.char_id(ch);
            if c3 == UNK_ID {
                unknown_chars = true;
                char_lp += -16.0;
            } else {
                let bos_lp = self.char_log_prob(b1, b2, c3);
                char_lp += bos_lp;
                if alpha > 0.0 {
                    if idx == 0 {
                        let pre_lp = self.char_log_prob(pre_c1, pre_c2, c3);
                        char_lp += alpha * (pre_lp - bos_lp).clamp(-1.5, 1.8);
                    } else if idx == 1 && b2 != UNK_ID {
                        let pre_lp = self.char_log_prob(pre_c2, b2, c3);
                        char_lp += (0.5 * alpha) * (pre_lp - bos_lp).clamp(-1.5, 1.8);
                    }
                }
            }
            b1 = b2;
            b2 = c3;
        }
        (char_lp, unknown_chars)
    }

    /// Convenience wrapper over [`Self::score_char_with_decayed_pre_clause_state`].
    #[must_use]
    pub fn score_char_with_decayed_pre_clause(
        &self,
        pre_han: &str,
        alpha: f32,
        text: &str,
    ) -> (f32, bool) {
        let (pre_c1, pre_c2) = self.char_context_state(pre_han);
        self.score_char_with_decayed_pre_clause_state(pre_c1, pre_c2, alpha, text)
    }

    /// Computes bounded decayed first-word cross-clause PMI from precomputed `(pre_w1, pre_w2)`
    /// word state to the leading word token of `terms`.
    #[must_use]
    pub fn score_first_word_cross_clause_pmi_with_state(
        &self,
        pre_w1: Option<u32>,
        pre_w2: u32,
        word_alpha: f32,
        terms: &[String],
    ) -> f32 {
        if word_alpha <= 0.0 || pre_w2 == WORD_BOS_ID || pre_w2 == WORD_UNK_ID {
            return 0.0;
        }
        let Some(first_term) = terms.first() else {
            return 0.0;
        };
        let first_id = if let Some(id) = self.lookup_word(first_term.as_str()) {
            id
        } else {
            let tokens = self.tokenize_words(first_term);
            match tokens.first().copied() {
                Some(id) => id,
                None => return 0.0,
            }
        };
        if first_id == WORD_UNK_ID {
            return 0.0;
        }
        let Some(cond) = self.direct_word_log_prob(pre_w1, pre_w2, first_id) else {
            return 0.0;
        };
        let uni = self.word_uni_ln(first_id).unwrap_or(-12.0);
        (cond - uni).clamp(-1.5, 3.0) * word_alpha
    }

    /// Convenience wrapper over [`Self::score_first_word_cross_clause_pmi_with_state`].
    #[must_use]
    pub fn score_first_word_cross_clause_pmi(
        &self,
        pre_han: &str,
        word_alpha: f32,
        terms: &[String],
    ) -> f32 {
        let (pre_w1, pre_w2) = self.word_context_state(pre_han);
        self.score_first_word_cross_clause_pmi_with_state(pre_w1, pre_w2, word_alpha, terms)
    }

    /// Length-neutral MKN word-collocation PMI across adjacent word transitions in
    /// `[trailing_han_slice(history), terms...]`.
    pub fn word_collocation_pmi(&self, history: &str, terms: &[String]) -> f32 {
        let (w1, w2) = self.word_context_state(history);
        self.score_word_pmi_with_state(w1, w2, terms)
    }
}

/// Stack-allocated [`ContinuationScorer`] adapter for `Lexicon::decode_language_guided` that
/// interpolates a bounded decayed pre-clause tail (`pre_clause_tail`) across the first two
/// characters of a new clause (after an intra-sentence comma or soft dialogue carry-over) while
/// keeping `decode_language_guided`'s signature and lexical score identity untouched.
pub struct ClauseAwareContinuationScorer<'a> {
    lm: &'a HybridLanguageModel,
    pre_c1: u16,
    pre_c2: u16,
    has_pre_clause: bool,
    alpha: f32,
}

impl<'a> ClauseAwareContinuationScorer<'a> {
    #[must_use]
    pub fn new(lm: &'a HybridLanguageModel, pre_clause_tail: Option<&str>, alpha: f32) -> Self {
        if let Some(tail) = pre_clause_tail.filter(|t| !t.is_empty() && alpha > 0.0) {
            let (pre_c1, pre_c2) = lm.char_context_state(tail);
            Self {
                lm,
                pre_c1,
                pre_c2,
                has_pre_clause: true,
                alpha,
            }
        } else {
            Self {
                lm,
                pre_c1: BOS_ID,
                pre_c2: BOS_ID,
                has_pre_clause: false,
                alpha: 0.0,
            }
        }
    }
}

impl ContinuationScorer for ClauseAwareContinuationScorer<'_> {
    fn continuation_log_probability(&self, history: &str, text: &str) -> f32 {
        if !self.has_pre_clause || self.alpha <= 0.0 {
            return self.lm.char_continuation_score(history, text).0;
        }
        if history.is_empty() {
            return self
                .lm
                .score_char_with_decayed_pre_clause_state(
                    self.pre_c1,
                    self.pre_c2,
                    self.alpha,
                    text,
                )
                .0;
        }
        let mut h_chars = history.chars();
        if let (Some(h0), None) = (h_chars.next(), h_chars.next()) {
            let c_h0 = self.lm.char_id(h0);
            let mut b1 = BOS_ID;
            let mut b2 = c_h0;
            let mut lp = 0.0_f32;
            for (idx, ch) in text.chars().enumerate() {
                let c3 = self.lm.char_id(ch);
                if c3 == UNK_ID {
                    lp += -16.0;
                } else {
                    let bos_lp = self.lm.char_log_prob(b1, b2, c3);
                    lp += bos_lp;
                    if idx == 0 && c_h0 != UNK_ID {
                        let pre_lp = self.lm.char_log_prob(self.pre_c2, c_h0, c3);
                        lp += (0.5 * self.alpha) * (pre_lp - bos_lp).clamp(-1.5, 1.8);
                    }
                }
                b1 = b2;
                b2 = c3;
            }
            return lp;
        }
        self.lm.char_continuation_score(history, text).0
    }

    fn history_characters(&self) -> usize {
        2
    }
}

fn is_han(c: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&c) || ('\u{4e00}'..='\u{9fff}').contains(&c)
}

fn single_char(s: &str) -> Option<char> {
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => Some(ch),
        _ => None,
    }
}

fn is_boundary_pmi_function_char(c: char) -> bool {
    matches!(
        c,
        '的' | '了'
            | '在'
            | '是'
            | '我'
            | '你'
            | '他'
            | '她'
            | '它'
            | '不'
            | '没'
            | '就'
            | '也'
            | '都'
            | '把'
            | '被'
            | '给'
            | '到'
            | '向'
            | '从'
            | '和'
            | '与'
            | '或'
            | '而'
            | '但'
            | '着'
            | '过'
            | '呢'
            | '吧'
            | '吗'
            | '啊'
            | '呀'
            | '啦'
            | '哦'
            | '这'
            | '那'
            | '哪'
            | '一'
            | '个'
    )
}

impl WordTransitionModel for HybridLanguageModel {
    fn bonus(&self, previous: &str, next: &str) -> f32 {
        self.transition_score(None, Some(previous), next)
    }

    fn minimum_input_bytes(&self) -> usize {
        1
    }

    fn supports_signed_transition(&self) -> bool {
        true
    }

    fn transition_score(&self, prev2: Option<&str>, prev1: Option<&str>, next: &str) -> f32 {
        let Some(p1_str) = prev1 else {
            return 0.0;
        };
        let w2 = self.word_id(p1_str);
        let w3 = self.word_id(next);
        let w1 = prev2.map(|p| self.word_id(p));

        let word_pmi = if let Some(cond) = self.direct_word_log_prob(w1, w2, w3) {
            let uni = self.word_uni_ln(w3).unwrap_or(-12.0);
            (cond - 0.90 * uni).clamp(-3.0, 5.0)
        } else {
            0.0
        };
        let char_pmi = self.boundary_char_pmi(prev2, p1_str, next);
        if word_pmi != 0.0 {
            (0.65 * word_pmi + 0.35 * char_pmi).clamp(-3.5, 5.0)
        } else {
            (0.65 * char_pmi).clamp(-3.0, 3.5)
        }
    }
}

impl ContinuationScorer for HybridLanguageModel {
    fn continuation_log_probability(&self, history: &str, text: &str) -> f32 {
        self.char_continuation_score(history, text).0
    }

    fn history_characters(&self) -> usize {
        2
    }
}

fn validate_bucket_dir(
    data: &[u8],
    dir_off: usize,
    vocab_size: usize,
    total_cnt: usize,
) -> io::Result<()> {
    let mut prev = 0_usize;
    for i in 0..=vocab_size {
        let off = dir_off
            .checked_add(i * 4)
            .ok_or_else(|| invalid("CNIMELM1 bucket dir overflow"))?;
        let val = read_u32(data, off)? as usize;
        if (i == 0 && val != 0) || val < prev || val > total_cnt {
            return Err(invalid("CNIMELM1 bucket dir non-monotonic or out of range"));
        }
        prev = val;
    }
    if prev != total_cnt {
        return Err(invalid("CNIMELM1 bucket dir sentinel mismatch"));
    }
    Ok(())
}

fn read_u16(data: &[u8], offset: usize) -> io::Result<u16> {
    let end = offset.checked_add(2).ok_or_else(|| invalid("CNIMELM1 u16 overflow"))?;
    let b = data.get(offset..end).ok_or_else(|| invalid("CNIMELM1 u16 eof"))?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32(data: &[u8], offset: usize) -> io::Result<u32> {
    let end = offset.checked_add(4).ok_or_else(|| invalid("CNIMELM1 u32 overflow"))?;
    let b = data.get(offset..end).ok_or_else(|| invalid("CNIMELM1 u32 eof"))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_u64(data: &[u8], offset: usize) -> io::Result<u64> {
    let end = offset.checked_add(8).ok_or_else(|| invalid("CNIMELM1 u64 overflow"))?;
    let b = data.get(offset..end).ok_or_else(|| invalid("CNIMELM1 u64 eof"))?;
    Ok(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

#[cfg(test)]
mod next_word_tests {
    use super::*;

    #[test]
    fn predict_next_words_promotes_trigram_suppresses_stopwords_and_handles_oov_and_boundaries() {
        // IDs: 0=<unk>, 1=<bos>, 2=<eos>, 3=<pad>, 4="的", 5="今天", 6="天气", 7="很好", 8="预报", 9="我们"
        let words = vec![
            ("<unk>".to_owned(), 1e-6, 1.0),
            ("<bos>".to_owned(), 1e-6, 1.0),
            ("<eos>".to_owned(), 1e-6, 1.0),
            ("<pad>".to_owned(), 1e-6, 1.0),
            ("的".to_owned(), 0.08, 0.5),
            ("今天".to_owned(), 0.01, 0.5),
            ("天气".to_owned(), 0.005, 0.5),
            ("很好".to_owned(), 0.004, 0.5),
            ("预报".to_owned(), 0.003, 0.5),
            ("我们".to_owned(), 0.02, 0.5),
        ];
        // Chars: 0..3 special, 4='魑', 5='魅', 6='魍'
        let chars = vec![
            ('\0', 1e-6, 1.0),
            ('\u{0001}', 1e-6, 1.0),
            ('\u{0002}', 1e-6, 1.0),
            ('\u{0003}', 1e-6, 1.0),
            ('魑', 1e-4, 0.5),
            ('魅', 1e-4, 0.5),
            ('魍', 1e-4, 0.5),
        ];
        let bytes = encode_hybrid_lm(HybridLmBuildInput {
            words,
            chars,
            word_bigrams: vec![
                // After "天气"(6): "的"(4) has slightly higher raw prob than "预报"(8),
                // but PMI + word-length + stopword suppression must rank "预报" above "的".
                (6, 4, 0.12, 0.5),
                (6, 8, 0.10, 0.5),
                (6, 7, 0.09, 0.5),
                // Repeat self "天气" should be skipped on bigram-only.
                (6, 6, 0.50, 0.5),
            ],
            word_trigrams: vec![
                // ("今天"(5), "天气"(6), "很好"(7)) trigram must beat bigram-only "预报"(8).
                (5, 6, 7, 0.25),
            ],
            char_bigrams: vec![(4, 5, 0.4, 0.5), (5, 6, 0.4, 0.5)],
            char_trigrams: vec![(4, 5, 6, 0.7)],
        })
        .expect("encode lm");
        let lm = HybridLanguageModel::from_bytes(bytes).expect("open lm");

        // Sentence boundary truncation must return empty after punctuation/ASCII.
        assert_eq!(lm.extract_trailing_words("今天天气，"), (None, None));
        assert_eq!(lm.extract_trailing_words("今天天气123"), (None, None));
        assert_eq!(
            lm.extract_trailing_words("之前，今天天气"),
            (Some("今天".to_owned()), Some("天气".to_owned()))
        );

        // Bigram-only after "天气": "预报" & "很好" beat stopword "的"; self-repeat skipped.
        let bi = lm.predict_next_words(None, "天气", 5);
        assert_eq!(bi[0].text, "预报");
        assert!(bi.iter().all(|c| c.text != "天气"));
        let stop_pos = bi.iter().position(|c| c.text == "的").unwrap();
        assert!(stop_pos > 1, "stopword '的' must be suppressed below content words");

        // Trigram ("今天", "天气") promotes "很好" to #1.
        let tri = lm.predict_next_words(Some("今天"), "天气", 5);
        assert_eq!(tri[0].text, "很好");
        assert!(tri[0].hit_trigram);

        // OOV word falls back to char 3-gram / 2-gram.
        let oov = lm.predict_next_words(None, "魑魅", 4);
        assert_eq!(oov[0].text, "魍");
        assert!(oov[0].char_fallback);
    }

    #[test]
    fn v2_supports_word_vocab_above_65k() {
        let total_words = 70_000_usize;
        let mut words = Vec::with_capacity(total_words);
        words.push(("<unk>".to_owned(), 1e-8, 1.0));
        words.push(("<s>".to_owned(), 1e-4, 1.0));
        for i in 2..total_words {
            words.push((format!("词{i}"), 1e-5, 0.5));
        }
        let target_id = 68_500_u32;
        let next_id = 68_501_u32;
        words[target_id as usize] = ("预判断".to_owned(), 0.01, 0.5);
        words[next_id as usize] = ("单测".to_owned(), 0.01, 0.5);
        let chars = vec![
            ('\0', 1e-6, 1.0),
            ('\x01', 1e-4, 1.0),
            ('预', 0.02, 0.5),
            ('判', 0.02, 0.5),
            ('断', 0.02, 0.5),
            ('单', 0.02, 0.5),
            ('测', 0.02, 0.5),
        ];
        let bytes = encode_hybrid_lm_v2(HybridLmBuildInputV2 {
            words,
            chars,
            word_bigrams: vec![(target_id, next_id, 0.55, 0.4)],
            word_trigrams: vec![(1, target_id, next_id, 0.70)],
            char_bigrams: vec![(2, 3, 0.5, 0.4), (3, 4, 0.5, 0.4)],
            char_trigrams: vec![(2, 3, 4, 0.6)],
        })
        .expect("encode v2");
        let lm = HybridLanguageModel::from_bytes(bytes).expect("open v2");
        assert_eq!(lm.word_id("预判断"), target_id);
        assert_eq!(lm.word_id("单测"), next_id);
        let lp = lm.word_log_prob(Some(1), target_id, next_id);
        assert!(lp > -1.0 && lp < 0.0, "expected trigram prob, got {lp}");
        let next = lm.predict_next_words(None, "预判断", 3);
        assert_eq!(next[0].text, "单测");
    }

    #[test]
    fn modal_tail_helper_and_prefix_completion_filter_noise_and_recover_compounds() {
        for tail in ["吗", "真的吗", "好吧", "怎么呢", "好么", "是啊", "行嘛"] {
            assert!(is_sentence_final_modal_tail(tail), "expected modal tail: {tail}");
        }
        for keep in ["有什么", "怎么", "这么", "那么", "多么", "看了", "天气"] {
            assert!(!is_sentence_final_modal_tail(keep), "unexpected modal tail: {keep}");
        }

        let words = vec![
            ("<unk>".to_owned(), 1e-8, 1.0),
            ("<s>".to_owned(), 1e-4, 1.0),
            ("<eos>".to_owned(), 1e-6, 1.0),
            ("<pad>".to_owned(), 1e-6, 1.0),
            ("不好".to_owned(), 0.01, 0.5),
            ("意思".to_owned(), 0.01, 0.5),
            ("不好意思".to_owned(), 1e-9, 0.5),
            ("中华".to_owned(), 0.01, 0.5),
            ("人民".to_owned(), 0.01, 0.5),
            ("共和国".to_owned(), 0.01, 0.5),
            ("人民共和国".to_owned(), 1e-9, 0.5),
            ("哈哈哈".to_owned(), 0.02, 0.5),
            ("哈哈".to_owned(), 0.02, 0.5),
            ("呵呵".to_owned(), 0.02, 0.5),
            ("问题".to_owned(), 0.01, 0.5),
        ];
        let chars = vec![
            ('\0', 1e-6, 1.0),
            ('\x01', 1e-4, 1.0),
            ('不', 0.02, 0.5),
            ('好', 0.02, 0.5),
            ('意', 0.02, 0.5),
            ('思', 0.02, 0.5),
            ('中', 0.02, 0.5),
            ('华', 0.02, 0.5),
            ('人', 0.02, 0.5),
            ('民', 0.02, 0.5),
            ('共', 0.02, 0.5),
            ('和', 0.02, 0.5),
            ('国', 0.02, 0.5),
        ];
        let bytes = encode_hybrid_lm_v2(HybridLmBuildInputV2 {
            words,
            chars,
            // Noise interjections have high raw bigram prob after "不好"(4) and "人民"(8),
            // yet must be filtered from public recall while prefix completion recovers compounds.
            word_bigrams: vec![
                (4, 11, 0.40, 0.5),
                (4, 12, 0.30, 0.5),
                (4, 13, 0.20, 0.5),
                (8, 11, 0.40, 0.5),
                (8, 14, 0.05, 0.5),
            ],
            word_trigrams: vec![],
            char_bigrams: vec![],
            char_trigrams: vec![],
        })
        .expect("encode v2");
        let lm = HybridLanguageModel::from_bytes(bytes).expect("open v2");

        let after_buhao = lm.predict_next_words(None, "不好", 5);
        assert!(
            after_buhao.iter().all(|c| !is_public_noise_interjection(&c.text)),
            "interjections must be filtered from public recall: {after_buhao:?}"
        );
        assert_eq!(after_buhao[0].text, "意思");

        // Multi-word commit "中华人民" is OOV as a single token, so RMM splits it into
        // ("中华", "人民") and prefix completion recovers "共和国" from "人民共和国".
        let after_zhrm = lm.predict_next_words(None, "中华人民", 5);
        assert!(
            after_zhrm.iter().any(|c| c.text == "共和国"),
            "expected RMM + prefix completion to recall 共和国: {after_zhrm:?}"
        );
    }

    #[test]
    fn unattested_locked_boundary_stats_detects_bound_chimera_and_spares_attested_or_unlocked_words() {
        let words = vec![
            ("<unk>".to_owned(), 1e-8, 1.0),
            ("<s>".to_owned(), 1e-4, 1.0),
            ("刹那".to_owned(), 0.005, 0.5),
            ("开放".to_owned(), 0.005, 0.5),
            ("张".to_owned(), 0.002, 0.5),
            ("间".to_owned(), 0.002, 0.5),
            ("跟".to_owned(), 0.005, 0.5),
            ("着".to_owned(), 0.005, 0.5),
            ("但".to_owned(), 0.010, 0.5),
        ];
        // Chars: 0=\0, 1=\x01(BOS), 2=刹, 3=那, 4=间, 5=张, 6=开, 7=放, 8=跟, 9=但, 10=着
        let chars = vec![
            ('\0', 1e-6, 1.0),
            ('\x01', 1e-4, 1.0),
            ('刹', 0.0002, 0.5),
            ('那', 0.003, 0.1),
            ('间', 0.001, 0.5),
            ('张', 0.001, 0.5),
            ('开', 0.002, 0.5),
            ('放', 0.002, 0.5),
            ('跟', 0.004, 0.5),
            ('但', 0.010, 0.5),
            ('着', 0.003, 0.5),
        ];
        let bytes = encode_hybrid_lm_v2(HybridLmBuildInputV2 {
            words,
            chars,
            word_bigrams: vec![(6, 7, 0.02, 0.5)], // "跟"+"着" attested wbi with PMI >= -0.8
            word_trigrams: vec![],
            char_bigrams: vec![
                (2, 3, 0.90, 0.5),   // 刹->那 intra_lp = ln(0.90) > -0.25
                (3, 5, 0.05, 0.5),   // 那->张 high bigram theft
                (6, 7, 0.60, 0.5),   // 开->放 intra_lp = ln(0.60) = -0.51 <= -0.25 (unlocked)
                (7, 5, 0.05, 0.5),
                (8, 9, 0.0002, 0.5), // 跟->但 very negative PMI (< -1.0)
            ],
            char_trigrams: vec![
                (1, 2, 3, 0.90),
                (2, 3, 4, 0.70), // 刹那间 attested
                (1, 6, 7, 0.60),
            ],
        })
        .expect("encode v2");
        let lm = HybridLanguageModel::from_bytes(bytes).expect("open v2");

        // Attested ("刹那", '间') has ctri('刹','那','间'), so returns None.
        assert_eq!(lm.unattested_locked_boundary_stats(None, "刹那", '间'), None);

        // Unattested bound ("刹那", '张') returns Some((intra_lp, bigram_theft)) with intra_lp > -0.25.
        let chimera = lm.unattested_locked_boundary_stats(None, "刹那", '张');
        assert!(chimera.is_some(), "expected unattested Chimera stats for 刹那+张");
        let (intra_lp, theft) = chimera.unwrap();
        assert!(intra_lp > -0.25 && theft > 0.0, "got intra={intra_lp}, theft={theft}");

        // Unlocked word ("开放", '张') has intra_lp = ln(0.60) <= -0.25, so returns None.
        assert_eq!(lm.unattested_locked_boundary_stats(None, "开放", '张'), None);

        // Anti-correlated high-frequency singleton pair ('跟', '但') returns positive deficit;
        // attested word bigram ('跟', '着') with PMI >= -0.8 returns 0.0.
        let deficit = lm.repelling_singleton_pair_deficit('跟', '但');
        assert!(deficit > 0.0, "expected positive deficit for 跟+但, got {deficit}");
        assert_eq!(lm.repelling_singleton_pair_deficit('跟', '着'), 0.0);
    }

    #[test]
    fn unified_particle_helpers_and_intra_sentence_comma_extractor_respect_boundaries() {
        for ch in [
            '吗', '呢', '吧', '啊', '呀', '嘛', '啦', '呗', '咯', '喽', '呐', '哇', '哟', '哩',
            '嘞', '哦', '噢', '呵', '啵',
        ] {
            assert!(is_clause_final_modal_clitic(ch), "missing modal clitic: {ch}");
            assert!(
                is_sentence_final_modal_tail(&format!("好{ch}")),
                "modal tail out of sync for {ch}"
            );
        }
        for ch in ['的', '地', '得', '了', '着', '过', '们'] {
            assert!(is_medial_structural_particle(ch));
            assert!(!is_clause_final_modal_clitic(ch));
        }

        // Intra-sentence comma extraction (positive)
        assert_eq!(extract_intra_sentence_pre_comma_han("今天天气，"), Some("今天天气"));
        assert_eq!(extract_intra_sentence_pre_comma_han("前一句。虽然下雨， "), Some("虽然下雨"));
        assert_eq!(extract_intra_sentence_pre_comma_han("苹果、"), Some("苹果"));
        assert_eq!(extract_intra_sentence_pre_comma_han("今天天气,"), Some("今天天气"));
        assert_eq!(
            extract_intra_sentence_pre_comma_han("一二三四五六七八九十甲乙丙，"),
            Some("二三四五六七八九十甲乙丙")
        );

        // Terminal punctuation, numeric/code commas, single Han char, or no comma (negative)
        for blocked in [
            "今天天气。",
            "今天天气？",
            "今天天气！",
            "今天天气；",
            "今天天气\n",
            "今天天气!",
            "1,000,",
            "foo, ",
            "我，",
            "今天天气",
            "",
        ] {
            assert_eq!(
                extract_intra_sentence_pre_comma_han(blocked),
                None,
                "expected None for {blocked:?}"
            );
        }
    }

    #[test]
    fn decayed_pre_comma_scoring_and_clause_aware_scorer_bound_cross_comma_bias() {
        // IDs: 0=<unk>, 1=<s>, 2="苹果", 3="果肉", 4="果然", 5="虽然", 6="但是"
        let words = vec![
            ("<unk>".to_owned(), 1e-8, 1.0),
            ("<s>".to_owned(), 1e-4, 1.0),
            ("苹果".to_owned(), 0.005, 0.5),
            ("果肉".to_owned(), 0.002, 0.5),
            ("果然".to_owned(), 0.004, 0.5),
            ("虽然".to_owned(), 0.008, 0.5),
            ("但是".to_owned(), 0.010, 0.5),
        ];
        // Chars: 0=\0, 1=\x01(BOS), 2=苹, 3=果, 4=肉, 5=然, 6=虽, 7=但, 8=是
        let chars = vec![
            ('\0', 1e-6, 1.0),
            ('\x01', 1e-4, 1.0),
            ('苹', 0.002, 0.5),
            ('果', 0.003, 0.5),
            ('肉', 0.002, 0.5),
            ('然', 0.004, 0.5),
            ('虽', 0.003, 0.5),
            ('但', 0.008, 0.5),
            ('是', 0.020, 0.5),
        ];
        let bytes = encode_hybrid_lm_v2(HybridLmBuildInputV2 {
            words,
            chars,
            word_bigrams: vec![(5, 6, 0.35, 0.5)], // 虽然 -> 但是 strong discourse link
            word_trigrams: vec![],
            char_bigrams: vec![
                (2, 3, 0.92, 0.5), // 苹->果 locked
                (3, 4, 0.85, 0.5), // 果->肉 strong intra-word bigram
                (3, 5, 0.40, 0.5), // 果->然
            ],
            char_trigrams: vec![
                (1, 2, 3, 0.92),
                (2, 3, 4, 0.90), // 苹+果 -> 肉 huge bleed if comma erased
                (1, 3, 5, 0.45), // BOS+果 -> 然
            ],
        })
        .expect("encode v2");
        let lm = HybridLanguageModel::from_bytes(bytes).expect("open v2");

        // extract_trailing_words remains strict after comma
        assert_eq!(lm.extract_trailing_words("苹果，"), (None, None));
        assert!(lm.is_locked_char_pair('苹', '果'));
        assert!(!lm.is_locked_char_pair('虽', '但'));

        // Cross-comma char bias over 2 chars is strictly bounded by +0.675 nats at alpha=0.25
        let (bos_lp, _) = lm.char_continuation_score("", "果肉");
        let (decayed_lp, _) = lm.score_char_with_decayed_pre_clause("苹果", COMMA_CHAR_ALPHA, "果肉");
        assert!(
            decayed_lp - bos_lp <= 0.675 + 1e-4,
            "cross-comma char bias exceeded cap: delta={}",
            decayed_lp - bos_lp
        );

        // ClauseAwareContinuationScorer is segmentation-invariant across 2-char vs 1+1-char edges
        let scorer = ClauseAwareContinuationScorer::new(&lm, Some("苹果"), COMMA_CHAR_ALPHA);
        let one_word = scorer.continuation_log_probability("", "果然");
        let two_words = scorer.continuation_log_probability("", "果")
            + scorer.continuation_log_probability("果", "然");
        assert!(
            (one_word - two_words).abs() < 1e-5,
            "scorer drift: one={one_word}, two={two_words}"
        );

        // Word-level cross-comma discourse PMI stays positive and bounded
        let word_pmi =
            lm.score_first_word_cross_clause_pmi("虽然", COMMA_WORD_ALPHA, &["但是".to_owned()]);
        assert!(
            word_pmi > 0.5 && word_pmi <= 3.0 * COMMA_WORD_ALPHA + 1e-5,
            "unexpected cross-comma word PMI: {word_pmi}"
        );
    }

    #[test]
    fn round5_s2_s4_pair_pmi_max_intra_word_floor_and_tail_backoff_excess() {
        let words = vec![
            ("<unk>".to_owned(), 1e-6_f64, 0.5_f64),
            ("<bos>".to_owned(), 1e-6, 0.5),
            ("拿".to_owned(), 0.008, 0.5),
            ("着".to_owned(), 0.025, 0.5),
            ("能拉".to_owned(), 0.002, 0.5),
            ("斯".to_owned(), 0.006, 0.5),
            ("好".to_owned(), 0.020, 0.5),
        ];
        let chars = vec![
            ('\u{0000}', 1e-6_f64, 0.5_f64),
            ('\u{0001}', 1e-6, 0.5),
            ('拿', 0.008, 0.5),
            ('着', 0.025, 0.5),
            ('磨', 0.004, 0.5),
            ('叽', 0.0002, 0.5),
            ('好', 0.020, 0.5),
            ('看', 0.018, 0.5),
            ('能', 0.015, 0.5),
            ('拉', 0.008, 0.5),
            ('斯', 0.004, 0.5),
        ];
        let bytes = encode_hybrid_lm_v2(HybridLmBuildInputV2 {
            words,
            chars,
            word_bigrams: vec![(2, 3, 0.002, 0.5)], // ("拿","着") artificially starved by Jieba merge
            word_trigrams: vec![],
            char_bigrams: vec![
                (2, 3, 0.45, 0.5),  // ('拿','着') positive
                (6, 7, 0.40, 0.5),  // ('好','看') attested written word
                (9, 10, 0.35, 0.5), // ('拉','斯') foreign transliteration bigram
            ],
            char_trigrams: vec![],
        })
        .expect("encode v2");
        let lm = HybridLanguageModel::from_bytes(bytes).expect("open v2");

        // S2.4: max(word_pmi, char_pmi) stays positive despite starved word bigram
        let pmi = lm.pair_empirical_pmi("拿", "着").unwrap();
        assert!(pmi > 1.0, "expected max(word, char) PMI > 1.0, got {pmi}");

        // S4.2: unattested tail char-bigram backoff excess catches `能拉|斯`
        let excess = lm.unattested_tail_char_bigram_backoff_excess("能拉", '斯');
        assert!(
            excess > 1.0 && excess <= 4.2,
            "expected positive backoff excess for 能拉|斯, got {excess}"
        );
        assert_eq!(lm.unattested_tail_char_bigram_backoff_excess("能拉", '好'), 0.0);
    }

    #[test]
    fn c1_1_surgical_boundary_char_pmi_uses_prev2_only_for_attested_content_pairs() {
        // Construct a tiny v2 LM where:
        // - `本机` is an attested 2-char content word in word vocab; `('本','机','命')` has a
        //   strong char trigram while `('级','命')` alone would inflate without `prev2='本'`.
        // - `拿他` is NOT an attested word (and `'他'` is a pronoun/function char), so `prev2='拿'`
        //   must NOT be injected on `("拿", "他") -> "一"`.
        let words = vec![
            ("<unk>".to_owned(), 1e-6_f64, 0.5_f64),
            ("<s>".to_owned(), 1e-6, 0.5),
            ("本机".to_owned(), 0.01, 0.5),
            ("本级".to_owned(), 0.01, 0.5),
            ("命令行".to_owned(), 0.01, 0.5),
            ("拿".to_owned(), 0.01, 0.5),
            ("他".to_owned(), 0.02, 0.5),
            ("一点".to_owned(), 0.01, 0.5),
            ("天气".to_owned(), 0.01, 0.5),
        ];
        let chars = vec![
            ('\u{0000}', 1e-6_f64, 0.5_f64),
            ('\u{0001}', 1e-6, 0.5),
            ('本', 0.01, 0.5),
            ('机', 0.01, 0.5),
            ('级', 0.01, 0.5),
            ('命', 0.005, 0.5),
            ('拿', 0.01, 0.5),
            ('他', 0.02, 0.5),
            ('一', 0.03, 0.5),
            ('天', 0.01, 0.5),
            ('气', 0.01, 0.5),
            ('死', 0.005, 0.5),
        ];
        // ids: 本=2, 机=3, 级=4, 命=5, 拿=6, 他=7, 一=8, 天=9, 气=10, 死=11
        let bytes = encode_hybrid_lm_v2(HybridLmBuildInputV2 {
            words,
            chars,
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![
                (2, 3, 0.30, 0.5),  // 本机
                (2, 4, 0.30, 0.05), // 本级 (strong backoff penalty when backing off!)
                (3, 5, 0.05, 0.5),  // 机->命
                (4, 5, 0.05, 0.5),  // 级->命
                (6, 7, 0.25, 0.05), // 拿->他 (strong backoff penalty if prev2 were used!)
                (7, 8, 0.20, 0.5),  // 他->一
                (9, 10, 0.30, 0.05), // 天->气 (would penalize 每天|气->死 if multi-char prev2 leaked!)
                (10, 11, 0.20, 0.5), // 气->死
            ],
            char_trigrams: vec![
                (2, 3, 5, 0.40), // 本机 -> 命 strong trigram
            ],
        })
        .expect("encode v2");
        let lm = HybridLanguageModel::from_bytes(bytes).expect("open v2");

        // Split `本|机 -> 命令行` must match merged `本机 -> 命令行` via surgical prev2='本'.
        let pmi_split_ji = lm.boundary_char_pmi(Some("本"), "机", "命令行");
        let pmi_merged_ji = lm.boundary_char_pmi(None, "本机", "命令行");
        let pmi_split_grade = lm.boundary_char_pmi(Some("本"), "级", "命令行");
        assert!(
            (pmi_split_ji - pmi_merged_ji).abs() < 1e-6,
            "surgical prev2 must align split 本|机 -> 命令行 ({pmi_split_ji}) with merged 本机 -> 命令行 ({pmi_merged_ji})"
        );
        assert!(
            pmi_split_ji > pmi_split_grade + 1.0,
            "surgical prev2 must let 本|机 -> 命令行 beat 本|级 -> 命令行: ji={pmi_split_ji}, grade={pmi_split_grade}"
        );

        // Pronoun/non-word pair `拿|他 -> 一点` must NOT suffer prev2 backoff penalty.
        let pmi_with_na = lm.boundary_char_pmi(Some("拿"), "他", "一点");
        let pmi_without_na = lm.boundary_char_pmi(Some("<s>"), "他", "一点");
        assert!(
            (pmi_with_na - pmi_without_na).abs() < 1e-6,
            "pronoun/non-word pair must ignore prev2: with_na={pmi_with_na}, without_na={pmi_without_na}"
        );

        // Multi-char `prev2` whose tail char + `prev1` accidentally matches an attested word
        // (`每天` + `气` -> `"天气"`) is NOT a 1+1 split and must NOT inject `prev2` backoff.
        let pmi_multi_p2 = lm.boundary_char_pmi(Some("每天"), "气", "死了");
        let pmi_bos_qi = lm.boundary_char_pmi(Some("<s>"), "气", "死了");
        assert!(
            (pmi_multi_p2 - pmi_bos_qi).abs() < 1e-6,
            "multi-char prev2 must not hallucinate cross-word 2-char pair: multi={pmi_multi_p2}, bos={pmi_bos_qi}"
        );

        // Unseen `prev2` char must map cleanly without panic or UNK distortion.
        let pmi_unk = lm.boundary_char_pmi(Some("魑"), "机", "命令行");
        let pmi_bos = lm.boundary_char_pmi(Some("<s>"), "机", "命令行");
        assert!((pmi_unk - pmi_bos).abs() < 1e-6);
    }

    #[test]
    fn t9_single_into_multi_bigram_excess_and_cross_term_pmi_hygiene() {
        // Synthetic LM mirroring:
        // 1) `喜欢 | 神 | 色调` stealing `神 -> 色` char bigram (`神色`) without word bigram or trigram.
        // 2) `发端于` (OOV in word vocab, split into `发端` + `于`) farming intra-term PMI.
        // 3) `暗 | 物质 | 见` farming positive PMI across split boundary `暗 -> 物质`.
        let words = vec![
            ("<unk>".to_owned(), 1e-6_f64, 0.5_f64),
            ("<s>".to_owned(), 1e-6, 0.5),
            ("神".to_owned(), 0.01, 0.5),
            ("色调".to_owned(), 0.005, 0.5),
            ("好".to_owned(), 0.02, 0.5),
            ("暗".to_owned(), 0.005, 0.5),
            ("物质".to_owned(), 0.005, 0.5),
            ("见".to_owned(), 0.02, 0.5),
            ("发端".to_owned(), 0.002, 0.5),
            ("于".to_owned(), 0.02, 0.5),
        ];
        // word ids: 2=神, 3=色调, 4=好, 5=暗, 6=物质, 7=见, 8=发端, 9=于
        let chars = vec![
            ('\u{0000}', 1e-6_f64, 0.5_f64),
            ('\u{0001}', 1e-6, 0.5),
            ('欢', 0.01, 0.5),
            ('神', 0.01, 0.5),
            ('色', 0.005, 0.5),
            ('调', 0.005, 0.5),
            ('深', 0.01, 0.5),
            ('的', 0.05, 0.5),
            ('好', 0.02, 0.5),
        ];
        // char ids: 2=欢, 3=神, 4=色, 5=调, 6=深, 7=的, 8=好
        let bytes = encode_hybrid_lm_v2(HybridLmBuildInputV2 {
            words,
            chars,
            word_bigrams: vec![
                (4, 3, 0.30, 0.5), // 好 -> 色调 attested word bigram
                (5, 6, 0.45, 0.5), // 暗 -> 物质 high PMI
                (8, 9, 0.60, 0.5), // 发端 -> 于 high PMI (intra-OOV for 发端于)
            ],
            word_trigrams: vec![],
            char_bigrams: vec![
                (3, 4, 0.40, 0.5), // 神 -> 色 huge PMI (> 4.0)
                (6, 4, 0.40, 0.5), // 深 -> 色 huge PMI
                (7, 4, 0.40, 0.5), // 的 -> 色 (function char)
                (8, 4, 0.40, 0.5), // 好 -> 色 (has word bigram 好->色调)
            ],
            char_trigrams: vec![
                (6, 4, 5, 0.50), // 深 -> 色 -> 调 attested trigram
            ],
        })
        .expect("encode v2");
        let lm = HybridLanguageModel::from_bytes(bytes).expect("open v2");

        // 1) `喜欢 | 神 | 色调` triggers positive soft excess; attested trigram `深色调`,
        //    attested word bigram `好 | 色调`, and function char `的 | 色调` all return 0.0.
        let excess_shen =
            lm.unattested_single_into_multi_char_bigram_excess(Some('欢'), '神', "色调");
        assert!(
            excess_shen > 1.0 && excess_shen <= 3.8,
            "expected soft excess for 神|色调, got {excess_shen}"
        );
        assert_eq!(
            lm.unattested_single_into_multi_char_bigram_excess(Some('欢'), '深', "色调"),
            0.0,
            "attested char trigram 深->色->调 must not be penalized"
        );
        assert_eq!(
            lm.unattested_single_into_multi_char_bigram_excess(Some('欢'), '好', "色调"),
            0.0,
            "attested word bigram 好->色调 must not be penalized"
        );
        assert_eq!(
            lm.unattested_single_into_multi_char_bigram_excess(Some('欢'), '的', "色调"),
            0.0,
            "function char 的 must not be penalized"
        );

        // 2) OOV single term `发端于` farms intra-term PMI under legacy `score_word_pmi_with_state`,
        //    but gets 0.0 under `score_word_pmi_cross_term_with_state`.
        let (w1, w2) = lm.word_context_state("");
        let oov_terms = vec!["发端于".to_owned()];
        assert!(lm.score_word_pmi_with_state(w1, w2, &oov_terms) > 2.0);
        assert_eq!(
            lm.score_word_pmi_cross_term_with_state(w1, w2, &oov_terms, &[false]),
            0.0
        );

        // 3) Split-word boundary suppression blocks `暗 | 物质` from farming positive PMI.
        let split_terms = vec!["暗".to_owned(), "物质".to_owned(), "见".to_owned()];
        assert!(
            lm.score_word_pmi_cross_term_with_state(w1, w2, &split_terms, &[false, false, false])
                > 2.0
        );
        assert_eq!(
            lm.score_word_pmi_cross_term_with_state(w1, w2, &split_terms, &[false, true, false]),
            0.0
        );
    }
}
