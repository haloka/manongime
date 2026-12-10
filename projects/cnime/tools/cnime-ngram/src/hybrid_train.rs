use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::Instant;

use ime_lexicon::hybrid_lm::{HybridLanguageModel, HybridLmBuildInputV2, encode_hybrid_lm_v2};

const UNK_ID: u16 = 0;
const BOS_ID: u16 = 1;
const SENTINEL: u16 = u16::MAX;
const WORD_UNK_ID: u32 = 0;
const WORD_BOS_ID: u32 = 1;
const WORD_SENTINEL: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct Discount {
    d1: f64,
    d2: f64,
    d3: f64,
}

impl Discount {
    fn from_freq_of_freq(n1: u64, n2: u64, n3: u64, n4: u64) -> Self {
        let y = if n1 + 2 * n2 > 0 {
            (n1 as f64 / (n1 as f64 + 2.0 * n2 as f64)).clamp(0.15, 0.95)
        } else {
            0.75
        };
        let d1 = (1.0 - 2.0 * y * (n2 as f64 / n1.max(1) as f64)).clamp(0.15, 0.98);
        let d2 = (2.0 - 3.0 * y * (n3 as f64 / n2.max(1) as f64)).clamp(0.30, 1.95);
        let d3 = (3.0 - 4.0 * y * (n4 as f64 / n3.max(1) as f64)).clamp(0.50, 2.95);
        Self { d1, d2, d3 }
    }

    fn d(&self, count: u32) -> f64 {
        match count {
            0 => 0.0,
            1 => self.d1,
            2 => self.d2,
            _ => self.d3,
        }
    }
}

struct MknOutputs {
    uni_probs: Vec<f64>,
    uni_bo: Vec<f64>,
    bigrams: Vec<(u16, u16, f64, f64)>,
    trigrams: Vec<(u16, u16, u16, f64)>,
}

fn train_mkn_level(
    vocab_size: usize,
    tokens: &[u16],
    min_bi: u32,
    min_tri: u32,
    max_bi: usize,
    max_tri: usize,
) -> MknOutputs {
    let mut uni_counts = vec![0_u64; vocab_size];
    for &t in tokens {
        if t != SENTINEL && usize::from(t) < vocab_size {
            uni_counts[usize::from(t)] += 1;
        }
    }
    let total_tokens: u64 = uni_counts.iter().sum::<u64>().max(1);

    // 16-way sharded bigram collection: key = (w1 << 16) | w2
    let mut bi_counts: Vec<(u16, u16, u32)> = Vec::new();
    let mut bi_n = [0_u64; 5];
    let mut unique_predecessors = vec![0_u64; vocab_size];
    let mut total_unique_bigrams = 0_u64;

    for shard in 0_u16..16 {
        let mut keys = Vec::<u32>::new();
        let mut prev = BOS_ID;
        for &t in tokens {
            if t == SENTINEL {
                prev = BOS_ID;
                continue;
            }
            if (prev & 15) == shard {
                keys.push((u32::from(prev) << 16) | u32::from(t));
            }
            prev = t;
        }
        keys.sort_unstable();
        let mut i = 0;
        while i < keys.len() {
            let k = keys[i];
            let mut c = 1_u32;
            while i + (c as usize) < keys.len() && keys[i + (c as usize)] == k {
                c += 1;
            }
            let w1 = (k >> 16) as u16;
            let w2 = (k & 0xffff) as u16;
            if c <= 4 {
                bi_n[c as usize] += 1;
            }
            unique_predecessors[usize::from(w2)] += 1;
            total_unique_bigrams += 1;
            bi_counts.push((w1, w2, c));
            i += c as usize;
        }
    }
    let bi_disc = Discount::from_freq_of_freq(bi_n[1], bi_n[2], bi_n[3], bi_n[4]);

    // Continuation unigrams blended slightly with smoothed MLE unigram for rare vocab stability
    let mut uni_probs = vec![1e-8_f64; vocab_size];
    let denom_kn = total_unique_bigrams.max(1) as f64;
    for id in 0..vocab_size {
        let p_kn = unique_predecessors[id] as f64 / denom_kn;
        let p_mle = (uni_counts[id] as f64 + 0.5) / (total_tokens as f64 + vocab_size as f64);
        uni_probs[id] = (0.85 * p_kn + 0.15 * p_mle).max(1e-8);
    }

    // Group bigrams by w1 to compute exact bigram MKN probabilities and uni backoff gammas
    bi_counts.sort_unstable_by_key(|&(w1, w2, _)| (w1, w2));
    let mut uni_bo = vec![1.0_f64; vocab_size];
    let mut bi_map: HashMap<u32, (f64, u32)> = HashMap::with_capacity(bi_counts.len() / 2);
    let mut bi_scored: Vec<(f64, u16, u16, f64)> = Vec::with_capacity(bi_counts.len());

    let mut pos = 0;
    while pos < bi_counts.len() {
        let w1 = bi_counts[pos].0;
        let start = pos;
        let mut ctx_total = 0_u64;
        let mut n1 = 0_u64;
        let mut n2 = 0_u64;
        let mut n3 = 0_u64;
        while pos < bi_counts.len() && bi_counts[pos].0 == w1 {
            let c = bi_counts[pos].2;
            ctx_total += u64::from(c);
            match c {
                1 => n1 += 1,
                2 => n2 += 1,
                _ => n3 += 1,
            }
            pos += 1;
        }
        let denom = ctx_total.max(1) as f64;
        let gamma = ((bi_disc.d1 * n1 as f64 + bi_disc.d2 * n2 as f64 + bi_disc.d3 * n3 as f64)
            / denom)
            .clamp(1e-4, 0.99);
        uni_bo[usize::from(w1)] = gamma;

        for &(_, w2, c) in &bi_counts[start..pos] {
            let p_bo = gamma * uni_probs[usize::from(w2)];
            let p_bi = ((f64::from(c) - bi_disc.d(c)).max(0.0) / denom + p_bo).clamp(1e-12, 1.0);
            if c >= min_bi {
                let stolcke = f64::from(c) * (p_bi.ln() - p_bo.ln()).abs();
                bi_scored.push((stolcke, w1, w2, p_bi));
            }
            if c >= 2 {
                bi_map.insert((u32::from(w1) << 16) | u32::from(w2), (p_bi, c));
            }
        }
    }
    drop(bi_counts);

    // 16-way sharded trigram collection: key = (w1 << 32) | (w2 << 16) | w3
    let mut tri_n = [0_u64; 5];
    // First pass across shards to measure trigram discounts cleanly + retain c >= 2
    let mut tri_raw: Vec<(u16, u16, u16, u32)> = Vec::new();
    for shard in 0_u16..16 {
        let mut keys = Vec::<u64>::new();
        let mut p2 = BOS_ID;
        let mut p1 = BOS_ID;
        for &t in tokens {
            if t == SENTINEL {
                p2 = BOS_ID;
                p1 = BOS_ID;
                continue;
            }
            if (p2 & 15) == shard {
                keys.push((u64::from(p2) << 32) | (u64::from(p1) << 16) | u64::from(t));
            }
            p2 = p1;
            p1 = t;
        }
        keys.sort_unstable();
        let mut i = 0;
        while i < keys.len() {
            let k = keys[i];
            let mut c = 1_u32;
            while i + (c as usize) < keys.len() && keys[i + (c as usize)] == k {
                c += 1;
            }
            if c <= 4 {
                tri_n[c as usize] += 1;
            }
            if c >= min_tri.min(2) {
                let w1 = ((k >> 32) & 0xffff) as u16;
                let w2 = ((k >> 16) & 0xffff) as u16;
                let w3 = (k & 0xffff) as u16;
                tri_raw.push((w1, w2, w3, c));
            }
            i += c as usize;
        }
    }
    let tri_disc = Discount::from_freq_of_freq(tri_n[1], tri_n[2], tri_n[3], tri_n[4]);

    tri_raw.sort_unstable_by_key(|&(w1, w2, w3, _)| (w1, w2, w3));
    let mut tri_scored: Vec<(f64, u16, u16, u16, f64)> = Vec::with_capacity(tri_raw.len());
    let mut bi_bo_map: HashMap<u32, f64> = HashMap::new();

    let mut pos = 0;
    while pos < tri_raw.len() {
        let (w1, w2) = (tri_raw[pos].0, tri_raw[pos].1);
        let start = pos;
        let mut obs_sum = 0_u64;
        let mut n2 = 0_u64;
        let mut n3 = 0_u64;
        while pos < tri_raw.len() && tri_raw[pos].0 == w1 && tri_raw[pos].1 == w2 {
            let c = tri_raw[pos].3;
            obs_sum += u64::from(c);
            if c == 2 {
                n2 += 1;
            } else {
                n3 += 1;
            }
            pos += 1;
        }
        let ctx_key = (u32::from(w1) << 16) | u32::from(w2);
        let ctx_total = bi_map
            .get(&ctx_key)
            .map_or(obs_sum, |&(_, bc)| u64::from(bc).max(obs_sum));
        let n1 = ctx_total.saturating_sub(obs_sum);
        let denom = ctx_total.max(1) as f64;
        let gamma2 = ((tri_disc.d1 * n1 as f64 + tri_disc.d2 * n2 as f64 + tri_disc.d3 * n3 as f64)
            / denom)
            .clamp(1e-4, 0.99);
        bi_bo_map.insert(ctx_key, gamma2);

        for &(_, _, w3, c) in &tri_raw[start..pos] {
            if c < min_tri {
                continue;
            }
            let w23_key = (u32::from(w2) << 16) | u32::from(w3);
            let p_w23 = bi_map.get(&w23_key).map_or_else(
                || uni_bo[usize::from(w2)] * uni_probs[usize::from(w3)],
                |&(p, _)| p,
            );
            let p_bo = gamma2 * p_w23;
            let p_tri = ((f64::from(c) - tri_disc.d(c)).max(0.0) / denom + p_bo).clamp(1e-12, 1.0);
            let stolcke = f64::from(c) * (p_tri.ln() - p_bo.ln()).abs();
            tri_scored.push((stolcke, w1, w2, w3, p_tri));
        }
    }
    drop(tri_raw);

    // Stolcke entropy pruning for trigrams
    tri_scored.sort_unstable_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
    tri_scored.truncate(max_tri);
    let mut kept_contexts: HashSet<u32> = HashSet::with_capacity(tri_scored.len() / 2);
    let mut trigrams = Vec::with_capacity(tri_scored.len());
    for (_, w1, w2, w3, p) in tri_scored {
        kept_contexts.insert((u32::from(w1) << 16) | u32::from(w2));
        trigrams.push((w1, w2, w3, p));
    }

    // Stolcke entropy pruning for bigrams (always preserve contexts needed for trigram backoff!)
    bi_scored.sort_unstable_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
    let mut bigrams = Vec::with_capacity(max_bi.min(bi_scored.len()) + kept_contexts.len());
    let mut seen_bi: HashSet<u32> = HashSet::with_capacity(max_bi);
    for (_, w1, w2, p_bi) in &bi_scored {
        let key = (u32::from(*w1) << 16) | u32::from(*w2);
        if kept_contexts.contains(&key) {
            let gamma2 = bi_bo_map.get(&key).copied().unwrap_or(1.0);
            bigrams.push((*w1, *w2, *p_bi, gamma2));
            seen_bi.insert(key);
        }
    }
    for (_, w1, w2, p_bi) in bi_scored {
        if bigrams.len() >= max_bi {
            break;
        }
        let key = (u32::from(w1) << 16) | u32::from(w2);
        if seen_bi.insert(key) {
            let gamma2 = bi_bo_map.get(&key).copied().unwrap_or(1.0);
            bigrams.push((w1, w2, p_bi, gamma2));
        }
    }

    MknOutputs {
        uni_probs,
        uni_bo,
        bigrams,
        trigrams,
    }
}

fn is_han(c: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&c) || ('\u{4e00}'..='\u{9fff}').contains(&c)
}

struct MknOutputsV2 {
    uni_probs: Vec<f64>,
    uni_bo: Vec<f64>,
    bigrams: Vec<(u32, u32, f64, f64)>,
    trigrams: Vec<(u32, u32, u32, f64)>,
}

fn train_mkn_word_v2(
    vocab_size: usize,
    tokens: &[u32],
    min_bi: u32,
    min_tri: u32,
    max_bi: usize,
    max_tri: usize,
) -> MknOutputsV2 {
    let mut uni_counts = vec![0_u64; vocab_size];
    for &t in tokens {
        if t != WORD_SENTINEL && (t as usize) < vocab_size {
            uni_counts[t as usize] += 1;
        }
    }
    let total_tokens: u64 = uni_counts.iter().sum::<u64>().max(1);

    let mut bi_counts: Vec<(u32, u32, u32)> = Vec::new();
    let mut bi_n = [0_u64; 5];
    let mut unique_predecessors = vec![0_u64; vocab_size];
    let mut total_unique_bigrams = 0_u64;

    for shard in 0_u32..16 {
        let mut keys = Vec::<u64>::new();
        let mut prev = WORD_BOS_ID;
        for &t in tokens {
            if t == WORD_SENTINEL {
                prev = WORD_BOS_ID;
                continue;
            }
            if (prev & 15) == shard {
                keys.push((u64::from(prev) << 32) | u64::from(t));
            }
            prev = t;
        }
        keys.sort_unstable();
        let mut i = 0;
        while i < keys.len() {
            let k = keys[i];
            let mut c = 1_u32;
            while i + (c as usize) < keys.len() && keys[i + (c as usize)] == k {
                c += 1;
            }
            let w1 = (k >> 32) as u32;
            let w2 = (k & 0xffff_ffff) as u32;
            if c <= 4 {
                bi_n[c as usize] += 1;
            }
            if (w2 as usize) < vocab_size {
                unique_predecessors[w2 as usize] += 1;
            }
            total_unique_bigrams += 1;
            bi_counts.push((w1, w2, c));
            i += c as usize;
        }
    }
    let bi_disc = Discount::from_freq_of_freq(bi_n[1], bi_n[2], bi_n[3], bi_n[4]);

    let mut uni_probs = vec![1e-8_f64; vocab_size];
    let denom_kn = total_unique_bigrams.max(1) as f64;
    for id in 0..vocab_size {
        let p_kn = unique_predecessors[id] as f64 / denom_kn;
        let p_mle = (uni_counts[id] as f64 + 0.5) / (total_tokens as f64 + vocab_size as f64);
        uni_probs[id] = (0.85 * p_kn + 0.15 * p_mle).max(1e-8);
    }

    bi_counts.sort_unstable_by_key(|&(w1, w2, _)| (w1, w2));
    let mut uni_bo = vec![1.0_f64; vocab_size];
    let mut bi_map: HashMap<u64, (f64, u32)> = HashMap::with_capacity(bi_counts.len() / 2);
    let mut bi_scored: Vec<(f64, u32, u32, f64)> = Vec::with_capacity(bi_counts.len());

    let mut pos = 0;
    while pos < bi_counts.len() {
        let w1 = bi_counts[pos].0;
        let start = pos;
        let mut ctx_total = 0_u64;
        let mut n1 = 0_u64;
        let mut n2 = 0_u64;
        let mut n3 = 0_u64;
        while pos < bi_counts.len() && bi_counts[pos].0 == w1 {
            let c = bi_counts[pos].2;
            ctx_total += u64::from(c);
            match c {
                1 => n1 += 1,
                2 => n2 += 1,
                _ => n3 += 1,
            }
            pos += 1;
        }
        let denom = ctx_total.max(1) as f64;
        let gamma = ((bi_disc.d1 * n1 as f64 + bi_disc.d2 * n2 as f64 + bi_disc.d3 * n3 as f64)
            / denom)
            .clamp(1e-4, 0.99);
        if (w1 as usize) < vocab_size {
            uni_bo[w1 as usize] = gamma;
        }

        for &(_, w2, c) in &bi_counts[start..pos] {
            let p_bo = gamma * uni_probs.get(w2 as usize).copied().unwrap_or(1e-8);
            let p_bi = ((f64::from(c) - bi_disc.d(c)).max(0.0) / denom + p_bo).clamp(1e-12, 1.0);
            if c >= min_bi {
                let stolcke = f64::from(c) * (p_bi.ln() - p_bo.ln()).abs();
                bi_scored.push((stolcke, w1, w2, p_bi));
            }
            if c >= 2 {
                bi_map.insert((u64::from(w1) << 32) | u64::from(w2), (p_bi, c));
            }
        }
    }
    drop(bi_counts);

    let mut tri_n = [0_u64; 5];
    let mut tri_raw: Vec<(u32, u32, u32, u32)> = Vec::new();
    for shard in 0_u32..16 {
        let mut keys = Vec::<(u32, u32, u32)>::new();
        let mut p2 = WORD_BOS_ID;
        let mut p1 = WORD_BOS_ID;
        for &t in tokens {
            if t == WORD_SENTINEL {
                p2 = WORD_BOS_ID;
                p1 = WORD_BOS_ID;
                continue;
            }
            if (p2 & 15) == shard {
                keys.push((p2, p1, t));
            }
            p2 = p1;
            p1 = t;
        }
        keys.sort_unstable();
        let mut i = 0;
        while i < keys.len() {
            let k = keys[i];
            let mut c = 1_u32;
            while i + (c as usize) < keys.len() && keys[i + (c as usize)] == k {
                c += 1;
            }
            if c <= 4 {
                tri_n[c as usize] += 1;
            }
            if c >= min_tri.min(2) {
                tri_raw.push((k.0, k.1, k.2, c));
            }
            i += c as usize;
        }
    }
    let tri_disc = Discount::from_freq_of_freq(tri_n[1], tri_n[2], tri_n[3], tri_n[4]);

    tri_raw.sort_unstable_by_key(|&(w1, w2, w3, _)| (w1, w2, w3));
    let mut tri_scored: Vec<(f64, u32, u32, u32, f64)> = Vec::with_capacity(tri_raw.len());
    let mut bi_bo_map: HashMap<u64, f64> = HashMap::new();

    let mut pos = 0;
    while pos < tri_raw.len() {
        let (w1, w2) = (tri_raw[pos].0, tri_raw[pos].1);
        let start = pos;
        let mut obs_sum = 0_u64;
        let mut n2 = 0_u64;
        let mut n3 = 0_u64;
        while pos < tri_raw.len() && tri_raw[pos].0 == w1 && tri_raw[pos].1 == w2 {
            let c = tri_raw[pos].3;
            obs_sum += u64::from(c);
            if c == 2 {
                n2 += 1;
            } else {
                n3 += 1;
            }
            pos += 1;
        }
        let ctx_key = (u64::from(w1) << 32) | u64::from(w2);
        let ctx_total = bi_map
            .get(&ctx_key)
            .map_or(obs_sum, |&(_, bc)| u64::from(bc).max(obs_sum));
        let n1 = ctx_total.saturating_sub(obs_sum);
        let denom = ctx_total.max(1) as f64;
        let gamma2 = ((tri_disc.d1 * n1 as f64 + tri_disc.d2 * n2 as f64 + tri_disc.d3 * n3 as f64)
            / denom)
            .clamp(1e-4, 0.99);
        bi_bo_map.insert(ctx_key, gamma2);

        for &(_, _, w3, c) in &tri_raw[start..pos] {
            if c < min_tri {
                continue;
            }
            let w23_key = (u64::from(w2) << 32) | u64::from(w3);
            let p_w23 = bi_map.get(&w23_key).map_or_else(
                || {
                    uni_bo.get(w2 as usize).copied().unwrap_or(1.0)
                        * uni_probs.get(w3 as usize).copied().unwrap_or(1e-8)
                },
                |&(p, _)| p,
            );
            let p_bo = gamma2 * p_w23;
            let p_tri = ((f64::from(c) - tri_disc.d(c)).max(0.0) / denom + p_bo).clamp(1e-12, 1.0);
            let stolcke = f64::from(c) * (p_tri.ln() - p_bo.ln()).abs();
            tri_scored.push((stolcke, w1, w2, w3, p_tri));
        }
    }
    drop(tri_raw);

    tri_scored.sort_unstable_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
    tri_scored.truncate(max_tri);
    let mut kept_contexts: HashSet<u64> = HashSet::with_capacity(tri_scored.len() / 2);
    let mut trigrams = Vec::with_capacity(tri_scored.len());
    for (_, w1, w2, w3, p) in tri_scored {
        kept_contexts.insert((u64::from(w1) << 32) | u64::from(w2));
        trigrams.push((w1, w2, w3, p));
    }

    bi_scored.sort_unstable_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
    let mut bigrams = Vec::with_capacity(max_bi.min(bi_scored.len()) + kept_contexts.len());
    let mut seen_bi: HashSet<u64> = HashSet::with_capacity(max_bi);
    for (_, w1, w2, p_bi) in &bi_scored {
        let key = (u64::from(*w1) << 32) | u64::from(*w2);
        if kept_contexts.contains(&key) {
            let gamma2 = bi_bo_map.get(&key).copied().unwrap_or(1.0);
            bigrams.push((*w1, *w2, *p_bi, gamma2));
            seen_bi.insert(key);
        }
    }
    for (_, w1, w2, p_bi) in bi_scored {
        if bigrams.len() >= max_bi {
            break;
        }
        let key = (u64::from(w1) << 32) | u64::from(w2);
        if seen_bi.insert(key) {
            let gamma2 = bi_bo_map.get(&key).copied().unwrap_or(1.0);
            bigrams.push((w1, w2, p_bi, gamma2));
        }
    }

    MknOutputsV2 {
        uni_probs,
        uni_bo,
        bigrams,
        trigrams,
    }
}

fn tokenize_corpus_file(
    path: &Path,
    repeat: usize,
    word_to_id: &HashMap<&str, u32>,
    char_map: &HashMap<char, u16>,
    max_word_chars: usize,
    word_stream: &mut Vec<u32>,
    char_stream: &mut Vec<u16>,
) -> io::Result<()> {
    let mut file_words: Vec<u32> = Vec::new();
    let mut file_chars: Vec<u16> = Vec::new();
    let mut line_chars: Vec<char> = Vec::with_capacity(256);
    let mut buf = String::with_capacity(32);

    let file = File::open(path)?;
    for line_res in BufReader::with_capacity(1024 * 1024, file).lines() {
        let line = line_res?;
        line_chars.clear();
        line_chars.extend(line.chars());
        let mut i = 0;
        let mut has_han = false;
        while i < line_chars.len() {
            let ch = line_chars[i];
            if !is_han(ch) {
                if !file_words.last().is_some_and(|&x| x == WORD_SENTINEL) {
                    file_words.push(WORD_SENTINEL);
                    file_chars.push(SENTINEL);
                }
                i += 1;
                continue;
            }
            has_han = true;
            file_chars.push(char_map.get(&ch).copied().unwrap_or(UNK_ID));
            let max_l = (line_chars.len() - i).min(max_word_chars);
            let mut matched = None;
            for l in (2..=max_l).rev() {
                buf.clear();
                for &c in &line_chars[i..i + l] {
                    buf.push(c);
                }
                if let Some(&wid) = word_to_id.get(buf.as_str()) {
                    matched = Some((wid, l));
                    break;
                }
            }
            if let Some((wid, l)) = matched {
                file_words.push(wid);
                for &c in &line_chars[i + 1..i + l] {
                    file_chars.push(char_map.get(&c).copied().unwrap_or(UNK_ID));
                }
                i += l;
            } else {
                let mut tmp = [0_u8; 4];
                let s = ch.encode_utf8(&mut tmp);
                file_words.push(word_to_id.get(s as &str).copied().unwrap_or(WORD_UNK_ID));
                i += 1;
            }
        }
        if has_han {
            file_words.push(WORD_SENTINEL);
            file_chars.push(SENTINEL);
        }
    }

    for _ in 0..repeat.max(1) {
        word_stream.extend_from_slice(&file_words);
        char_stream.extend_from_slice(&file_chars);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    corpus_path: &Path,
    vocab_path: &Path,
    output_path: &Path,
    chat_corpus: Option<PathBuf>,
    chat_repeat: usize,
    max_word_vocab: usize,
    max_word_bi: usize,
    max_word_tri: usize,
    max_char_bi: usize,
    max_char_tri: usize,
) -> io::Result<()> {
    let started = Instant::now();
    let vocab_cap = max_word_vocab.clamp(2, 4_000_000);
    let mut word_list: Vec<String> = vec!["<unk>".to_owned(), "<s>".to_owned()];
    let mut char_set: Vec<char> = Vec::new();
    let mut char_map: HashMap<char, u16> = HashMap::new();
    let mut char_list: Vec<char> = vec!['\0', '\x01'];
    char_map.insert('\0', UNK_ID);
    char_map.insert('\x01', BOS_ID);

    let mut max_word_chars = 1_usize;
    for line in BufReader::new(File::open(vocab_path)?).lines() {
        let w = line?;
        let t = w.trim();
        if t.is_empty() || t == "<unk>" || t == "<s>" {
            continue;
        }
        for c in t.chars() {
            if is_han(c) && !char_map.contains_key(&c) && char_list.len() < 16380 {
                let id = char_list.len() as u16;
                char_map.insert(c, id);
                char_list.push(c);
                char_set.push(c);
            }
        }
        if word_list.len() < vocab_cap {
            max_word_chars = max_word_chars.max(t.chars().count());
            word_list.push(t.to_owned());
        }
    }
    let word_to_id: HashMap<&str, u32> = word_list
        .iter()
        .enumerate()
        .map(|(i, s)| (s.as_str(), i as u32))
        .collect();
    eprintln!(
        "Hybrid MKN V2: word_vocab={} char_vocab={} max_word_chars={}",
        word_list.len(),
        char_list.len(),
        max_word_chars
    );

    let mut word_stream: Vec<u32> = Vec::with_capacity(64_000_000);
    let mut char_stream: Vec<u16> = Vec::with_capacity(110_000_000);
    tokenize_corpus_file(
        corpus_path,
        1,
        &word_to_id,
        &char_map,
        max_word_chars,
        &mut word_stream,
        &mut char_stream,
    )?;
    if let Some(chat_path) = chat_corpus.as_deref()
        && chat_repeat > 0
    {
        tokenize_corpus_file(
            chat_path,
            chat_repeat,
            &word_to_id,
            &char_map,
            max_word_chars,
            &mut word_stream,
            &mut char_stream,
        )?;
    }
    eprintln!(
        "Tokenized in {:.2}s: word_stream={} char_stream={}",
        started.elapsed().as_secs_f64(),
        word_stream.len(),
        char_stream.len()
    );

    let word_mkn = train_mkn_word_v2(
        word_list.len(),
        &word_stream,
        3,
        3,
        max_word_bi,
        max_word_tri,
    );
    drop(word_stream);
    eprintln!(
        "Word MKN V2 ready in {:.2}s: bi={} tri={}",
        started.elapsed().as_secs_f64(),
        word_mkn.bigrams.len(),
        word_mkn.trigrams.len()
    );

    let char_mkn = train_mkn_level(
        char_list.len(),
        &char_stream,
        3,
        4,
        max_char_bi,
        max_char_tri,
    );
    drop(char_stream);
    eprintln!(
        "Char MKN ready in {:.2}s: bi={} tri={}",
        started.elapsed().as_secs_f64(),
        char_mkn.bigrams.len(),
        char_mkn.trigrams.len()
    );

    let words_vec = word_list
        .into_iter()
        .enumerate()
        .map(|(i, tok)| (tok, word_mkn.uni_probs[i], word_mkn.uni_bo[i]))
        .collect();
    let chars_vec = char_list
        .into_iter()
        .enumerate()
        .map(|(i, ch)| (ch, char_mkn.uni_probs[i], char_mkn.uni_bo[i]))
        .collect();

    let encoded = encode_hybrid_lm_v2(HybridLmBuildInputV2 {
        words: words_vec,
        chars: chars_vec,
        word_bigrams: word_mkn.bigrams,
        word_trigrams: word_mkn.trigrams,
        char_bigrams: char_mkn.bigrams,
        char_trigrams: char_mkn.trigrams,
    })?;

    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(output_path, &encoded)?;
    let verified = HybridLanguageModel::open(output_path)?;
    eprintln!(
        "Wrote & verified {} ({:.2} MiB) in {:.2}s",
        output_path.display(),
        verified.file_bytes() as f64 / (1024.0 * 1024.0),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}
