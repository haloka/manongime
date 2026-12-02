use std::collections::HashMap;
use std::io;
use std::path::Path;

use crate::format_v5::{crc32, invalid};
use crate::storage::Storage;
use crate::{ContinuationScorer, WordTransitionModel};

const MAGIC: &[u8; 8] = b"CNIMELM1";
const VERSION: u32 = 1;
const HEADER_LEN: usize = 72;
const QUANT_SCALE: f32 = 1024.0;
const UNK_ID: u16 = 0;
const BOS_ID: u16 = 1;

fn quantize_neg_ln(prob: f64) -> u16 {
    let clamped = prob.clamp(1e-18, 1.0);
    let q = (-clamped.ln() * f64::from(QUANT_SCALE)).round();
    (q as u64).min(u16::MAX as u64) as u16
}

fn dequantize_ln(q: u16) -> f32 {
    -(f32::from(q) / QUANT_SCALE)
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

/// Zero-copy mmap Hybrid Word+Char Modified Kneser-Ney 3-gram (`CNIMELM1`).
pub struct HybridLanguageModel {
    storage: Storage,
    word_to_id: HashMap<String, u16>,
    max_word_chars: usize,
    word_uni_ln: Vec<f32>,
    word_uni_bo: Vec<f32>,
    char_to_id: HashMap<char, u16>,
    char_uni_ln: Vec<f32>,
    char_uni_bo: Vec<f32>,
    word_vocab_size: usize,
    char_vocab_size: usize,
    wbi_dir: usize,
    wbi_recs: usize,
    wtri_dir: usize,
    wtri_recs: usize,
    cbi_dir: usize,
    cbi_recs: usize,
    ctri_dir: usize,
    ctri_recs: usize,
}

impl HybridLanguageModel {
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::from_storage(Storage::open(path)?)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> io::Result<Self> {
        Self::from_storage(Storage::owned(bytes))
    }

    fn from_storage(storage: Storage) -> io::Result<Self> {
        let data = storage.bytes();
        if data.len() < HEADER_LEN || &data[..8] != MAGIC {
            return Err(invalid("invalid CNIMELM1 magic or header"));
        }
        let version = read_u32(data, 8)?;
        let hlen = read_u32(data, 12)? as usize;
        let flen = read_u64(data, 16)? as usize;
        let stored_crc = read_u32(data, 24)?;
        if version != VERSION || hlen != HEADER_LEN || flen != data.len() {
            return Err(invalid("CNIMELM1 header mismatch"));
        }
        if crc32(&data[HEADER_LEN..]) != stored_crc {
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

        if word_vocab_size < 2 || char_vocab_size < 2 || word_vocab_off != HEADER_LEN {
            return Err(invalid("CNIMELM1 invalid vocab dims"));
        }

        let mut pos = word_vocab_off;
        let mut word_to_id = HashMap::with_capacity(word_vocab_size);
        let mut word_uni_ln = Vec::with_capacity(word_vocab_size);
        let mut word_uni_bo = Vec::with_capacity(word_vocab_size);
        let mut max_word_chars = 1_usize;
        for id in 0..word_vocab_size {
            let blen = *data.get(pos).ok_or_else(|| invalid("word len eof"))? as usize;
            pos += 1;
            let raw = data
                .get(pos..pos + blen)
                .ok_or_else(|| invalid("word bytes eof"))?;
            pos += blen;
            let s = std::str::from_utf8(raw).map_err(|_| invalid("non-utf8 word"))?;
            let pq = read_u16(data, pos)?;
            let boq = read_u16(data, pos + 2)?;
            pos += 4;
            max_word_chars = max_word_chars.max(s.chars().count());
            word_to_id.insert(s.to_owned(), id as u16);
            word_uni_ln.push(dequantize_ln(pq));
            word_uni_bo.push(dequantize_ln(boq));
        }
        if pos != char_vocab_off {
            return Err(invalid("CNIMELM1 char_vocab_off mismatch"));
        }

        let mut char_to_id = HashMap::with_capacity(char_vocab_size);
        let mut char_uni_ln = Vec::with_capacity(char_vocab_size);
        let mut char_uni_bo = Vec::with_capacity(char_vocab_size);
        for id in 0..char_vocab_size {
            let cp = read_u32(data, pos)?;
            let pq = read_u16(data, pos + 4)?;
            let boq = read_u16(data, pos + 6)?;
            pos += 8;
            let ch = char::from_u32(cp).ok_or_else(|| invalid("invalid char codepoint"))?;
            char_to_id.insert(ch, id as u16);
            char_uni_ln.push(dequantize_ln(pq));
            char_uni_bo.push(dequantize_ln(boq));
        }
        if pos != wbi_dir {
            return Err(invalid("CNIMELM1 wbi_dir mismatch"));
        }

        let wbi_recs = wbi_dir + (word_vocab_size + 1) * 4;
        let wtri_recs = wtri_dir + (word_vocab_size + 1) * 4;
        let cbi_recs = cbi_dir + (char_vocab_size + 1) * 4;
        let ctri_dir = cbi_recs + cbi_cnt * 6;
        let ctri_recs = ctri_dir + (char_vocab_size + 1) * 4;
        let mut pos = 0;
        let _ = &mut pos;
        let _ = ctri_recs;
        let expected_end = ctri_dir + (char_vocab_size + 1) * 4 + ctri_cnt * 6;
        if wbi_recs + wbi_cnt * 6 != wtri_dir
            || wtri_recs + wtri_cnt * 6 != cbi_dir
            || expected_end != data.len()
        {
            return Err(invalid("CNIMELM1 table bounds mismatch"));
        }

        Ok(Self {
            storage,
            word_to_id,
            max_word_chars,
            word_uni_ln,
            word_uni_bo,
            char_to_id,
            char_uni_ln,
            char_uni_bo,
            word_vocab_size,
            char_vocab_size,
            wbi_dir,
            wbi_recs,
            wtri_dir,
            wtri_recs,
            cbi_dir,
            cbi_recs,
            ctri_dir,
            ctri_recs,
        })
    }

    pub fn file_bytes(&self) -> usize {
        self.storage.bytes().len()
    }

    pub fn word_id(&self, word: &str) -> u16 {
        self.word_to_id.get(word).copied().unwrap_or(UNK_ID)
    }

    pub fn char_id(&self, ch: char) -> u16 {
        self.char_to_id.get(&ch).copied().unwrap_or(UNK_ID)
    }

    fn bucket_range(&self, dir_off: usize, bucket: u16) -> (usize, usize) {
        let data = self.storage.bytes();
        let off = dir_off + usize::from(bucket) * 4;
        let s = u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]) as usize;
        let e = u32::from_le_bytes([data[off + 4], data[off + 5], data[off + 6], data[off + 7]]) as usize;
        (s, e)
    }

    fn lookup_bigram(&self, dir_off: usize, recs_off: usize, k1: u16, k2: u16) -> Option<(f32, f32)> {
        let data = self.storage.bytes();
        let (lo0, hi0) = self.bucket_range(dir_off, k1);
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

    fn lookup_trigram(&self, dir_off: usize, recs_off: usize, k1: u16, k2: u16, k3: u16) -> Option<f32> {
        let data = self.storage.bytes();
        let (lo0, hi0) = self.bucket_range(dir_off, k1);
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
    pub fn word_log_prob(&self, w1: Option<u16>, w2: u16, w3: u16) -> f32 {
        if w3 == UNK_ID {
            return -14.0;
        }
        if let Some(prev2) = w1
            && usize::from(prev2) < self.word_vocab_size
        {
            if let Some(lp) = self.lookup_trigram(self.wtri_dir, self.wtri_recs, prev2, w2, w3) {
                return lp;
            }
            if let Some((_, bo2)) = self.lookup_bigram(self.wbi_dir, self.wbi_recs, prev2, w2) {
                return bo2 + self.word_bigram_log_prob(w2, w3);
            }
        }
        self.word_bigram_log_prob(w2, w3)
    }

    fn word_bigram_log_prob(&self, w2: u16, w3: u16) -> f32 {
        if usize::from(w2) < self.word_vocab_size
            && let Some((lp, _)) = self.lookup_bigram(self.wbi_dir, self.wbi_recs, w2, w3)
        {
            return lp;
        }
        let bo1 = self.word_uni_bo.get(usize::from(w2)).copied().unwrap_or(0.0);
        let uni = self.word_uni_ln.get(usize::from(w3)).copied().unwrap_or(-14.0);
        bo1 + uni
    }

    /// Computes interpolated MKN char log-probability `ln P(c3 | c1, c2)`.
    pub fn char_log_prob(&self, c1: u16, c2: u16, c3: u16) -> f32 {
        if c3 == UNK_ID {
            return -14.0;
        }
        if usize::from(c1) < self.char_vocab_size
            && let Some(lp) = self.lookup_trigram(self.ctri_dir, self.ctri_recs, c1, c2, c3)
        {
            return lp;
        }
        let bo2 = if usize::from(c1) < self.char_vocab_size {
            self.lookup_bigram(self.cbi_dir, self.cbi_recs, c1, c2)
                .map_or(0.0, |(_, bo)| bo)
        } else {
            0.0
        };
        let bi_or_uni = if usize::from(c2) < self.char_vocab_size
            && let Some((lp, _)) = self.lookup_bigram(self.cbi_dir, self.cbi_recs, c2, c3)
        {
            lp
        } else {
            let bo1 = self.char_uni_bo.get(usize::from(c2)).copied().unwrap_or(0.0);
            let uni = self.char_uni_ln.get(usize::from(c3)).copied().unwrap_or(-14.0);
            bo1 + uni
        };
        bo2 + bi_or_uni
    }

    /// Forward max-match tokenizer over UTF-8 text slices with zero intermediate String allocs.
    pub fn tokenize_words(&self, text: &str) -> Vec<u16> {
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
                if let Some(&id) = self.word_to_id.get(&rem[..end_byte]) {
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

    fn boundary_char_pmi(&self, prev_text: &str, next_text: &str) -> f32 {
        let mut prev_chars = prev_text.chars().rev();
        let mut c2 = prev_chars.next().map_or(BOS_ID, |c| self.char_id(c));
        let mut c1 = prev_chars.next().map_or(BOS_ID, |c| self.char_id(c));
        let mut total = 0.0_f32;
        for (idx, ch) in next_text.chars().enumerate() {
            let c3 = self.char_id(ch);
            if idx == 0 {
                let cond = self.char_log_prob(c1, c2, c3);
                let uni = self.char_uni_ln.get(usize::from(c3)).copied().unwrap_or(-14.0);
                total += (cond - uni).clamp(-4.0, 4.0);
            }
            c1 = c2;
            c2 = c3;
        }
        total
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
    pub fn word_context_state(&self, history: &str) -> (Option<u16>, u16) {
        let clause = Self::trailing_han_slice(history, 24);
        if clause.is_empty() {
            return (Some(BOS_ID), BOS_ID);
        }
        let hist_words = self.tokenize_words(clause);
        let w1 = hist_words
            .len()
            .checked_sub(2)
            .and_then(|i| hist_words.get(i))
            .copied()
            .or(Some(BOS_ID));
        let w2 = hist_words.last().copied().unwrap_or(BOS_ID);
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

    fn direct_word_log_prob(&self, w1: Option<u16>, w2: u16, w3: u16) -> Option<f32> {
        if w3 == UNK_ID || usize::from(w2) >= self.word_vocab_size {
            return None;
        }
        if let Some(prev2) = w1
            && usize::from(prev2) < self.word_vocab_size
            && let Some(lp) = self.lookup_trigram(self.wtri_dir, self.wtri_recs, prev2, w2, w3)
        {
            return Some(lp);
        }
        self.lookup_bigram(self.wbi_dir, self.wbi_recs, w2, w3)
            .map(|(lp, _)| lp)
    }

    /// Fast word-collocation PMI using precomputed `(w1, w2)` state.
    pub fn score_word_pmi_with_state(
        &self,
        mut w1: Option<u16>,
        mut w2: u16,
        terms: &[String],
    ) -> f32 {
        if terms.is_empty() {
            return 0.0;
        }
        let mut pmi = 0.0_f32;
        for term in terms {
            if let Some(&id) = self.word_to_id.get(term.as_str()) {
                if w2 != BOS_ID
                    && w2 != UNK_ID
                    && id != UNK_ID
                    && let Some(cond) = self.direct_word_log_prob(w1, w2, id)
                {
                    let uni = self
                        .word_uni_ln
                        .get(usize::from(id))
                        .copied()
                        .unwrap_or(-12.0);
                    pmi += (cond - uni).clamp(-2.0, 4.5);
                }
                w1 = Some(w2);
                w2 = id;
            } else {
                for w3 in self.tokenize_words(term) {
                    if w2 != BOS_ID
                        && w2 != UNK_ID
                        && w3 != UNK_ID
                        && let Some(cond) = self.direct_word_log_prob(w1, w2, w3)
                    {
                        let uni = self
                            .word_uni_ln
                            .get(usize::from(w3))
                            .copied()
                            .unwrap_or(-12.0);
                        pmi += (cond - uni).clamp(-2.0, 4.5);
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

    /// Length-neutral MKN word-collocation PMI across adjacent word transitions in
    /// `[trailing_han_slice(history), terms...]`.
    pub fn word_collocation_pmi(&self, history: &str, terms: &[String]) -> f32 {
        let (w1, w2) = self.word_context_state(history);
        self.score_word_pmi_with_state(w1, w2, terms)
    }
}

fn is_han(c: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&c) || ('\u{4e00}'..='\u{9fff}').contains(&c)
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
            let uni = self.word_uni_ln.get(usize::from(w3)).copied().unwrap_or(-12.0);
            (cond - 0.90 * uni).clamp(-3.0, 5.0)
        } else {
            0.0
        };
        let char_pmi = self.boundary_char_pmi(p1_str, next);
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

fn read_u16(data: &[u8], offset: usize) -> io::Result<u16> {
    let b = data.get(offset..offset + 2).ok_or_else(|| invalid("CNIMELM1 u16 eof"))?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32(data: &[u8], offset: usize) -> io::Result<u32> {
    let b = data.get(offset..offset + 4).ok_or_else(|| invalid("CNIMELM1 u32 eof"))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_u64(data: &[u8], offset: usize) -> io::Result<u64> {
    let b = data.get(offset..offset + 8).ok_or_else(|| invalid("CNIMELM1 u64 eof"))?;
    Ok(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}
