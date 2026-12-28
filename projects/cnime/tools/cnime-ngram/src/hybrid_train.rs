use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::Instant;

use ime_lexicon::hybrid_lm::{
    HybridLanguageModel, HybridLmBuildInputV2, encode_hybrid_lm_v2, is_clause_final_modal_clitic,
};

const UNK_ID: u16 = 0;
const BOS_ID: u16 = 1;
const EOS_ID: u16 = 2;
const PAD_ID: u16 = 3;
/// Mid-sentence non-Han context break (ASCII/digits/commas/brackets): resets n-gram state without `<eos>`.
const BREAK_SENTINEL: u16 = u16::MAX - 1;
/// True sentence/utterance boundary (`。！？!?；;…` or EOL after Han): emits `<eos>` and resets state.
const EOS_SENTINEL: u16 = u16::MAX;
const WORD_UNK_ID: u32 = 0;
const WORD_BOS_ID: u32 = 1;
const WORD_EOS_ID: u32 = 2;
const WORD_PAD_ID: u32 = 3;
const WORD_BREAK_SENTINEL: u32 = u32::MAX - 1;
const WORD_EOS_SENTINEL: u32 = u32::MAX;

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

#[cfg(test)]
fn train_mkn_level(
    vocab_size: usize,
    tokens: &[u16],
    min_bi: u32,
    min_tri: u32,
    max_bi: usize,
    max_tri: usize,
) -> MknOutputs {
    let empty_priors = HashMap::new();
    train_mkn_level_with_priors(
        vocab_size,
        tokens,
        min_bi,
        min_tri,
        max_bi,
        max_tri,
        &empty_priors,
    )
}

fn train_mkn_level_with_priors(
    vocab_size: usize,
    tokens: &[u16],
    min_bi: u32,
    min_tri: u32,
    max_bi: usize,
    max_tri: usize,
    char_pair_priors: &HashMap<(u16, u16), f64>,
) -> MknOutputs {
    let has_eos = usize::from(EOS_ID) < vocab_size;
    let mut uni_counts = vec![0_u64; vocab_size];
    let mut in_span = false;
    for &t in tokens {
        if t == EOS_SENTINEL {
            if in_span && has_eos {
                uni_counts[usize::from(EOS_ID)] += 1;
            }
            in_span = false;
        } else if t == BREAK_SENTINEL {
            in_span = false;
        } else if usize::from(t) < vocab_size {
            uni_counts[usize::from(t)] += 1;
            in_span = true;
        }
    }
    if in_span && has_eos {
        uni_counts[usize::from(EOS_ID)] += 1;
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
            if t == EOS_SENTINEL {
                if prev != BOS_ID && prev != PAD_ID && has_eos && (prev & 15) == shard {
                    keys.push((u32::from(prev) << 16) | u32::from(EOS_ID));
                }
                prev = BOS_ID;
                continue;
            }
            if t == BREAK_SENTINEL {
                prev = PAD_ID;
                continue;
            }
            if prev != PAD_ID && (prev & 15) == shard {
                keys.push((u32::from(prev) << 16) | u32::from(t));
            }
            prev = t;
        }
        if prev != BOS_ID && prev != PAD_ID && has_eos && (prev & 15) == shard {
            keys.push((u32::from(prev) << 16) | u32::from(EOS_ID));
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

    // Continuation unigrams blended slightly with smoothed MLE unigram, strictly normalized over
    // predicted tokens (excluding non-target BOS/PAD slots) so post-pruning backoff sums to 1.
    let mut uni_probs = vec![1e-8_f64; vocab_size];
    let denom_kn = total_unique_bigrams.max(1) as f64;
    let mut uni_sum = 0.0_f64;
    for id in 0..vocab_size {
        if id == usize::from(BOS_ID) || id == usize::from(PAD_ID) {
            uni_probs[id] = 1e-8;
            continue;
        }
        let p_kn = unique_predecessors[id] as f64 / denom_kn;
        let p_mle = (uni_counts[id] as f64 + 0.5) / (total_tokens as f64 + vocab_size as f64);
        let p = (0.85 * p_kn + 0.15 * p_mle).max(1e-8);
        uni_probs[id] = p;
        uni_sum += p;
    }
    if uni_sum > 0.0 {
        for (id, p) in uni_probs.iter_mut().enumerate() {
            if id != usize::from(BOS_ID) && id != usize::from(PAD_ID) {
                *p /= uni_sum;
            }
        }
    }

    // Group bigrams by w1 to compute exact bigram MKN probabilities and uni backoff gammas
    bi_counts.sort_unstable_by_key(|&(w1, w2, _)| (w1, w2));
    let mut uni_bo = vec![1.0_f64; vocab_size];
    let mut ctx_totals = vec![0_u64; vocab_size];
    let mut bi_map: HashMap<u32, (f64, u32)> = HashMap::with_capacity(bi_counts.len() / 2);
    let mut bi_scored: Vec<(f64, u16, u16, f64)> = Vec::with_capacity(bi_counts.len());
    let mut obs_prior_counts: HashMap<u32, u32> = HashMap::with_capacity(char_pair_priors.len());
    let mut pushed_prior_idx: HashMap<u32, usize> = HashMap::with_capacity(char_pair_priors.len());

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
        ctx_totals[usize::from(w1)] = ctx_total;
        let gamma = ((bi_disc.d1 * n1 as f64 + bi_disc.d2 * n2 as f64 + bi_disc.d3 * n3 as f64)
            / denom)
            .clamp(1e-4, 0.99);
        uni_bo[usize::from(w1)] = gamma;

        for &(_, w2, c) in &bi_counts[start..pos] {
            let pair_key = (u32::from(w1) << 16) | u32::from(w2);
            let is_lex_prior = char_pair_priors.contains_key(&(w1, w2));
            if is_lex_prior {
                obs_prior_counts.insert(pair_key, c);
            }
            let p_bo = gamma * uni_probs[usize::from(w2)];
            let p_bi = ((f64::from(c) - bi_disc.d(c)).max(0.0) / denom + p_bo).clamp(1e-12, 1.0);
            if c >= min_bi {
                // Avoid storing genuinely repelling low-count cross-word coincidences in explicit
                // `cbi` slots: require negative PMI under BOTH continuation (`p_kn`) and MLE
                // (`p_mle`) marginals so legitimate collocations involving high-diversity chars
                // (e.g. `成|词`, `收|好`, `骑|在`) are never pruned while anti-correlated boundary
                // noise (`只|加`, `改|吧`, `段|语`) stays out of `cbi`. Always preserve BOS/EOS
                // edges, high-weight Trusted 2-char lexicon priors, and high-count pairs (`c >= 60`).
                let is_special = w1 == BOS_ID || w2 == EOS_ID;
                let kn_pmi = p_bi.ln() - uni_probs[usize::from(w2)].ln();
                let mle_denom = (uni_counts[usize::from(w1)].max(1) as f64)
                    * (uni_counts[usize::from(w2)].max(1) as f64);
                let mle_pmi = ((f64::from(c) * (total_tokens as f64)) / mle_denom)
                    .max(1e-12)
                    .ln();
                let is_repelling_noise =
                    !is_special && !is_lex_prior && c < 60 && kn_pmi < -0.50 && mle_pmi < -0.50;
                if !is_repelling_noise {
                    let stolcke = f64::from(c) * (p_bi.ln() - p_bo.ln()).abs();
                    if is_lex_prior {
                        pushed_prior_idx.insert(pair_key, bi_scored.len());
                    }
                    bi_scored.push((stolcke, w1, w2, p_bi));
                }
            }
            if c >= 2 {
                bi_map.insert(pair_key, (p_bi, c));
            }
        }
    }
    drop(bi_counts);

    // Calibrated Bayesian intra-word char-bigram prior floor for truly corpus-sparse (`obs < 10`)
    // high-weight Trusted 2-char modern words: eliminates OOV char-backoff cliffs without
    // altering any corpus-attested (`obs >= 10`) pair (such as literary words `神色`) or BOS/EOS
    // transitions, and is strictly renormalized afterwards for exact mass conservation.
    if !char_pair_priors.is_empty() {
        let mut prior_items: Vec<((u16, u16), f64)> =
            char_pair_priors.iter().map(|(&k, &w)| (k, w)).collect();
        prior_items.sort_unstable_by_key(|&(k, _)| k);
        let corpus_scale = (total_tokens as f64 / 2.5e10).max(1.0 / 3_000.0);
        for ((c1, c2), lex_w) in prior_items {
            if usize::from(c1) >= vocab_size || usize::from(c2) >= vocab_size || c1 < 4 || c2 < 4 {
                continue;
            }
            let pair_key = (u32::from(c1) << 16) | u32::from(c2);
            let obs = obs_prior_counts.get(&pair_key).copied().unwrap_or(0);
            if obs >= 10 {
                continue;
            }
            let expected_cnt = lex_w * corpus_scale;
            let pseudo_cnt = (0.40 * expected_cnt).clamp(4.0, 90.0);
            let ctx_c1 = ctx_totals[usize::from(c1)].max(200) as f64;
            let p_bayes = pseudo_cnt / (ctx_c1 + pseudo_cnt);
            let p_min_uni = (uni_probs[usize::from(c2)] * 2.0).max(1e-6);
            let p_floor = p_bayes.max(p_min_uni).clamp(1e-6, 0.045);
            if let Some(&idx) = pushed_prior_idx.get(&pair_key) {
                if bi_scored[idx].3 < p_floor {
                    bi_scored[idx].3 = p_floor;
                }
                bi_scored[idx].0 = bi_scored[idx].0.max(60.0);
            } else {
                bi_scored.push((60.0, c1, c2, p_floor));
            }
        }
    }

    // 16-way sharded trigram collection: key = (w1 << 32) | (w2 << 16) | w3
    // Skip degenerate `(BOS, BOS, t)` trigrams: sentence-initial probabilities are already modeled
    // exactly by bigram `(BOS, t)` with full singleton counts, avoiding duplicate budget waste and
    // artificial `bo2(BOS, BOS)` distortion.
    let mut tri_n = [0_u64; 5];
    // First pass across shards to measure trigram discounts cleanly + retain c >= min_tri.min(2)
    let mut tri_raw: Vec<(u16, u16, u16, u32)> = Vec::new();
    for shard in 0_u16..16 {
        let mut keys = Vec::<u64>::new();
        let mut p2 = BOS_ID;
        let mut p1 = BOS_ID;
        for &t in tokens {
            if t == EOS_SENTINEL {
                if p1 != BOS_ID && p1 != PAD_ID && p2 != PAD_ID && has_eos && (p2 & 15) == shard {
                    keys.push((u64::from(p2) << 32) | (u64::from(p1) << 16) | u64::from(EOS_ID));
                }
                p2 = BOS_ID;
                p1 = BOS_ID;
                continue;
            }
            if t == BREAK_SENTINEL {
                p2 = PAD_ID;
                p1 = PAD_ID;
                continue;
            }
            if p1 != BOS_ID && p1 != PAD_ID && p2 != PAD_ID && (p2 & 15) == shard {
                keys.push((u64::from(p2) << 32) | (u64::from(p1) << 16) | u64::from(t));
            }
            p2 = p1;
            p1 = t;
        }
        if p1 != BOS_ID && p1 != PAD_ID && p2 != PAD_ID && has_eos && (p2 & 15) == shard {
            keys.push((u64::from(p2) << 32) | (u64::from(p1) << 16) | u64::from(EOS_ID));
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

    let mut pos = 0;
    while pos < tri_raw.len() {
        let (w1, w2) = (tri_raw[pos].0, tri_raw[pos].1);
        let start = pos;
        let mut obs_sum = 0_u64;
        let mut n1_obs = 0_u64;
        let mut n2 = 0_u64;
        let mut n3 = 0_u64;
        while pos < tri_raw.len() && tri_raw[pos].0 == w1 && tri_raw[pos].1 == w2 {
            let c = tri_raw[pos].3;
            obs_sum += u64::from(c);
            match c {
                1 => n1_obs += 1,
                2 => n2 += 1,
                _ => n3 += 1,
            }
            pos += 1;
        }
        let ctx_key = (u32::from(w1) << 16) | u32::from(w2);
        let ctx_total = bi_map
            .get(&ctx_key)
            .map_or(obs_sum, |&(_, bc)| u64::from(bc).max(obs_sum));
        let n1 = n1_obs + ctx_total.saturating_sub(obs_sum);
        let denom = ctx_total.max(1) as f64;
        let gamma2 = ((tri_disc.d1 * n1 as f64 + tri_disc.d2 * n2 as f64 + tri_disc.d3 * n3 as f64)
            / denom)
            .clamp(1e-4, 0.99);

        // Guard against repelling/weak cross-word bigram contexts: do not let sparse
        // anti-correlated pairs anchor trigrams (which would also force-reinsert them into `cbi`),
        // unless the trigram exhibits an overwhelming (`>= 25x`) compound lift over `P(w3|w2)`.
        let (ctx_p_bi, ctx_bi_c) = bi_map.get(&ctx_key).copied().unwrap_or((0.0, 0));
        let ctx_kn_pmi = ctx_p_bi.max(1e-12).ln() - uni_probs[usize::from(w2)].ln();
        let ctx_mle_denom = (uni_counts[usize::from(w1)].max(1) as f64)
            * (uni_counts[usize::from(w2)].max(1) as f64);
        let ctx_mle_pmi = ((f64::from(ctx_bi_c.max(1)) * (total_tokens as f64)) / ctx_mle_denom)
            .max(1e-12)
            .ln();
        let neg_pmi_ctx = w1 != BOS_ID && ctx_bi_c < 60 && ctx_kn_pmi < -0.50 && ctx_mle_pmi < -0.50;
        let weak_cross_ctx = w1 != BOS_ID && ctx_total < 20 && ctx_mle_pmi < 0.0;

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
            if (neg_pmi_ctx || (w3 != EOS_ID && weak_cross_ctx)) && p_tri < p_w23 * 25.0 {
                continue;
            }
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
        if kept_contexts.contains(&key) && seen_bi.insert(key) {
            bigrams.push((*w1, *w2, *p_bi, 1.0));
        }
    }
    // Guarantee every kept trigram context has a bigram anchor for `bi_bo` even if `min_tri < min_bi`.
    for &key in &kept_contexts {
        if seen_bi.insert(key) {
            let w1 = (key >> 16) as u16;
            let w2 = (key & 0xffff) as u16;
            let p_bi = bi_map
                .get(&key)
                .map_or_else(|| uni_bo[usize::from(w1)] * uni_probs[usize::from(w2)], |&(p, _)| p);
            bigrams.push((w1, w2, p_bi, 1.0));
        }
    }
    for (_, w1, w2, p_bi) in bi_scored {
        if bigrams.len() >= max_bi {
            break;
        }
        let key = (u32::from(w1) << 16) | u32::from(w2);
        if seen_bi.insert(key) {
            bigrams.push((w1, w2, p_bi, 1.0));
        }
    }
    drop(bi_map);
    drop(seen_bi);

    renormalize_after_pruning_u16(&uni_probs, &mut uni_bo, &mut bigrams, &mut trigrams);

    MknOutputs {
        uni_probs,
        uni_bo,
        bigrams,
        trigrams,
    }
}

/// Strictly renormalizes `uni_bo` and every bigram's `bi_bo` after Stolcke entropy pruning so
/// pruned n-gram probability mass is returned to backoff rather than evaporating.
fn renormalize_after_pruning_u16(
    uni_probs: &[f64],
    uni_bo: &mut [f64],
    bigrams: &mut Vec<(u16, u16, f64, f64)>,
    trigrams: &mut Vec<(u16, u16, u16, f64)>,
) {
    let vocab_size = uni_probs.len();
    bigrams.sort_unstable_by_key(|&(w1, w2, _, _)| (w1, w2));
    bigrams.dedup_by_key(|b| (b.0, b.1));
    trigrams.sort_unstable_by_key(|&(w1, w2, w3, _)| (w1, w2, w3));
    trigrams.dedup_by_key(|t| (t.0, t.1, t.2));

    // Step 1: Renormalize `uni_bo[w1]` over all kept bigrams of `w1`.
    // Contexts with zero kept bigrams receive `uni_bo = 1.0` (zero spurious backoff tax).
    uni_bo.fill(1.0);
    let mut bi_norm_z = vec![1.0_f64; vocab_size];
    let mut pos = 0;
    while pos < bigrams.len() {
        let w1 = bigrams[pos].0;
        let start = pos;
        let mut sum_p_bi = 0.0_f64;
        let mut sum_p_uni = 0.0_f64;
        while pos < bigrams.len() && bigrams[pos].0 == w1 {
            let w2 = bigrams[pos].1;
            if w2 != BOS_ID && w2 != PAD_ID {
                sum_p_bi += bigrams[pos].2;
                sum_p_uni += uni_probs.get(usize::from(w2)).copied().unwrap_or(0.0);
            }
            pos += 1;
        }
        if sum_p_bi > 1.0 - 1e-4 {
            let scale = (1.0 - 1e-4) / sum_p_bi;
            for b in &mut bigrams[start..pos] {
                if b.1 != BOS_ID && b.1 != PAD_ID {
                    b.2 *= scale;
                }
            }
            sum_p_bi = 1.0 - 1e-4;
        }
        let rem_num = (1.0 - sum_p_bi).max(1e-6);
        let rem_den = (1.0 - sum_p_uni).max(1e-6);
        let alpha = (rem_num / rem_den).clamp(1e-6, 1.0);
        if usize::from(w1) < vocab_size {
            uni_bo[usize::from(w1)] = alpha;
            bi_norm_z[usize::from(w1)] = sum_p_bi + alpha * (1.0 - sum_p_uni).max(0.0);
        }
    }

    // Step 1b: Drop any non-trigram-context, non-special char bigram whose probability fell below
    // its post-renormalization backoff (`p_bi <= uni_bo[w1] * p_uni(w2)`), then re-normalize once
    // so no stored bigram is ever weaker than an unseen backoff transition.
    let kept_tri_ctx: HashSet<u32> = trigrams
        .iter()
        .map(|&(w1, w2, _, _)| (u32::from(w1) << 16) | u32::from(w2))
        .collect();
    let prev_bi_len = bigrams.len();
    bigrams.retain(|&(w1, w2, p_bi, _)| {
        if w1 == BOS_ID || w2 == EOS_ID || kept_tri_ctx.contains(&((u32::from(w1) << 16) | u32::from(w2))) {
            return true;
        }
        let bo_p = uni_bo.get(usize::from(w1)).copied().unwrap_or(1.0)
            * uni_probs.get(usize::from(w2)).copied().unwrap_or(1e-8);
        p_bi > bo_p
    });
    if bigrams.len() != prev_bi_len {
        uni_bo.fill(1.0);
        bi_norm_z.fill(1.0);
        let mut pos2 = 0;
        while pos2 < bigrams.len() {
            let w1 = bigrams[pos2].0;
            let start = pos2;
            let mut sum_p_bi = 0.0_f64;
            let mut sum_p_uni = 0.0_f64;
            while pos2 < bigrams.len() && bigrams[pos2].0 == w1 {
                let w2 = bigrams[pos2].1;
                if w2 != BOS_ID && w2 != PAD_ID {
                    sum_p_bi += bigrams[pos2].2;
                    sum_p_uni += uni_probs.get(usize::from(w2)).copied().unwrap_or(0.0);
                }
                pos2 += 1;
            }
            if sum_p_bi > 1.0 - 1e-4 {
                let scale = (1.0 - 1e-4) / sum_p_bi;
                for b in &mut bigrams[start..pos2] {
                    if b.1 != BOS_ID && b.1 != PAD_ID {
                        b.2 *= scale;
                    }
                }
                sum_p_bi = 1.0 - 1e-4;
            }
            let rem_num = (1.0 - sum_p_bi).max(1e-6);
            let rem_den = (1.0 - sum_p_uni).max(1e-6);
            let alpha = (rem_num / rem_den).clamp(1e-6, 1.0);
            if usize::from(w1) < vocab_size {
                uni_bo[usize::from(w1)] = alpha;
                bi_norm_z[usize::from(w1)] = sum_p_bi + alpha * (1.0 - sum_p_uni).max(0.0);
            }
        }
    }

    // Step 2: Renormalize `bi_bo(w1, w2)` against the post-pruning bigram distribution `P_eval(w3 | w2)`.
    // Bigrams with zero kept trigrams retain `bi_bo = 1.0` (zero spurious trigram backoff tax).
    let mut kept_bi_idx: HashMap<u32, usize> = HashMap::with_capacity(bigrams.len());
    for (idx, b) in bigrams.iter_mut().enumerate() {
        b.3 = 1.0;
        kept_bi_idx.insert((u32::from(b.0) << 16) | u32::from(b.1), idx);
    }

    let mut pos = 0;
    while pos < trigrams.len() {
        let (w1, w2) = (trigrams[pos].0, trigrams[pos].1);
        let start = pos;
        let mut sum_p_tri = 0.0_f64;
        let mut sum_p_bo = 0.0_f64;
        while pos < trigrams.len() && trigrams[pos].0 == w1 && trigrams[pos].1 == w2 {
            let w3 = trigrams[pos].2;
            sum_p_tri += trigrams[pos].3;
            let w23_key = (u32::from(w2) << 16) | u32::from(w3);
            let p_bi_eval = kept_bi_idx
                .get(&w23_key)
                .map(|&idx| bigrams[idx].2)
                .unwrap_or_else(|| {
                    uni_bo.get(usize::from(w2)).copied().unwrap_or(1.0)
                        * uni_probs.get(usize::from(w3)).copied().unwrap_or(1e-8)
                });
            sum_p_bo += p_bi_eval;
            pos += 1;
        }
        if sum_p_tri > 1.0 - 1e-4 {
            let scale = (1.0 - 1e-4) / sum_p_tri;
            for t in &mut trigrams[start..pos] {
                t.3 *= scale;
            }
            sum_p_tri = 1.0 - 1e-4;
        }
        let z_w2 = bi_norm_z.get(usize::from(w2)).copied().unwrap_or(1.0);
        let rem_num = (1.0 - sum_p_tri).max(1e-6);
        let rem_den = (z_w2 - sum_p_bo).max(1e-6);
        let alpha2 = (rem_num / rem_den).clamp(1e-6, 1.0);
        let ctx_key = (u32::from(w1) << 16) | u32::from(w2);
        if let Some(&bi_idx) = kept_bi_idx.get(&ctx_key) {
            bigrams[bi_idx].3 = alpha2;
        }
    }
}

fn is_han(c: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&c) || ('\u{4e00}'..='\u{9fff}').contains(&c)
}

fn is_sentence_terminator(c: char) -> bool {
    matches!(c, '。' | '！' | '？' | '!' | '?' | '；' | ';' | '…')
}

fn is_closing_quote_or_space(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '”' | '’' | '』' | '」' | '》' | '】' | '）' | ')' | '"' | '\'' | ']' | '}'
        )
}

/// Returns `true` when the non-Han run starting at `line_chars[pos]` marks a genuine sentence or
/// utterance termination (rather than a mid-sentence ASCII/digit/comma/opening-quote interruption).
fn non_han_closes_sentence(line_chars: &[char], pos: usize) -> bool {
    let mut k = pos;
    while k < line_chars.len() && !is_han(line_chars[k]) {
        let c = line_chars[k];
        if is_sentence_terminator(c) {
            return true;
        }
        if !is_closing_quote_or_space(c) {
            return false;
        }
        k += 1;
    }
    // Reached end-of-line with only trailing closing quotes / whitespace after Han.
    k >= line_chars.len()
}

struct MknOutputsV2 {
    uni_probs: Vec<f64>,
    uni_bo: Vec<f64>,
    bigrams: Vec<(u32, u32, f64, f64)>,
    trigrams: Vec<(u32, u32, u32, f64)>,
}

#[cfg(test)]
fn train_mkn_word_v2(
    vocab_size: usize,
    tokens: &[u32],
    min_bi: u32,
    min_tri: u32,
    max_bi: usize,
    max_tri: usize,
) -> MknOutputsV2 {
    let empty_priors = HashMap::new();
    train_mkn_word_v2_with_priors(
        vocab_size,
        tokens,
        min_bi,
        min_tri,
        max_bi,
        max_tri,
        &empty_priors,
    )
}

fn train_mkn_word_v2_with_priors(
    vocab_size: usize,
    tokens: &[u32],
    min_bi: u32,
    min_tri: u32,
    max_bi: usize,
    max_tri: usize,
    word_priors: &HashMap<u32, f64>,
) -> MknOutputsV2 {
    let has_eos = (WORD_EOS_ID as usize) < vocab_size;
    let mut uni_counts = vec![0_u64; vocab_size];
    let mut in_span = false;
    for &t in tokens {
        if t == WORD_EOS_SENTINEL {
            if in_span && has_eos {
                uni_counts[WORD_EOS_ID as usize] += 1;
            }
            in_span = false;
        } else if t == WORD_BREAK_SENTINEL {
            in_span = false;
        } else if (t as usize) < vocab_size {
            uni_counts[t as usize] += 1;
            in_span = true;
        }
    }
    if in_span && has_eos {
        uni_counts[WORD_EOS_ID as usize] += 1;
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
            if t == WORD_EOS_SENTINEL {
                if prev != WORD_BOS_ID && prev != WORD_PAD_ID && has_eos && (prev & 15) == shard {
                    keys.push((u64::from(prev) << 32) | u64::from(WORD_EOS_ID));
                }
                prev = WORD_BOS_ID;
                continue;
            }
            if t == WORD_BREAK_SENTINEL {
                prev = WORD_PAD_ID;
                continue;
            }
            if prev != WORD_PAD_ID && (prev & 15) == shard {
                keys.push((u64::from(prev) << 32) | u64::from(t));
            }
            prev = t;
        }
        if prev != WORD_BOS_ID && prev != WORD_PAD_ID && has_eos && (prev & 15) == shard {
            keys.push((u64::from(prev) << 32) | u64::from(WORD_EOS_ID));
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

    // Smooth continuation unigrams so zero/low-count dictionary words admitted to lm-vocab never
    // collapse to the -18.421 (1e-8) unigram poison floor, and lift sparse high-weight Trusted
    // 2-char priors smoothly while maintaining exact probability mass conservation (sum == 1.0).
    let mut uni_probs = vec![1e-8_f64; vocab_size];
    let denom_kn = total_unique_bigrams.max(1) as f64;
    let predicted_vocab = vocab_size.saturating_sub(2).max(1) as f64;
    let alpha_kn = 0.75_f64;
    let mut uni_sum = 0.0_f64;
    for id in 0..vocab_size {
        if id == WORD_BOS_ID as usize || id == WORD_PAD_ID as usize {
            uni_probs[id] = 1e-8;
            continue;
        }
        let p_kn = (unique_predecessors[id] as f64 + alpha_kn)
            / (denom_kn + alpha_kn * predicted_vocab);
        let p_mle = (uni_counts[id] as f64 + 0.5) / (total_tokens as f64 + 0.5 * predicted_vocab);
        let mut p = (0.85 * p_kn + 0.15 * p_mle).max(1e-8);
        if uni_counts[id] < 5
            && let Some(&lex_w) = word_priors.get(&(id as u32))
        {
            let w_scale = (total_tokens as f64 / 1.5e10).max(1.0 / 3_000.0);
            let eff_u = (0.35 * lex_w * w_scale).clamp(2.0, 60.0);
            let p_prior = (eff_u + alpha_kn) / (denom_kn + alpha_kn * predicted_vocab);
            p = p.max(0.85 * p_prior);
        }
        uni_probs[id] = p;
        uni_sum += p;
    }
    if uni_sum > 0.0 {
        for (id, p) in uni_probs.iter_mut().enumerate() {
            if id != WORD_BOS_ID as usize && id != WORD_PAD_ID as usize {
                *p /= uni_sum;
            }
        }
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

    // Skip degenerate `(WORD_BOS_ID, WORD_BOS_ID, t)` trigrams: sentence-initial probabilities
    // are modeled directly by bigram `(WORD_BOS_ID, t)` with full singleton counts.
    let mut tri_n = [0_u64; 5];
    let mut tri_raw: Vec<(u32, u32, u32, u32)> = Vec::new();
    for shard in 0_u32..16 {
        let mut keys = Vec::<(u32, u32, u32)>::new();
        let mut p2 = WORD_BOS_ID;
        let mut p1 = WORD_BOS_ID;
        for &t in tokens {
            if t == WORD_EOS_SENTINEL {
                if p1 != WORD_BOS_ID
                    && p1 != WORD_PAD_ID
                    && p2 != WORD_PAD_ID
                    && has_eos
                    && (p2 & 15) == shard
                {
                    keys.push((p2, p1, WORD_EOS_ID));
                }
                p2 = WORD_BOS_ID;
                p1 = WORD_BOS_ID;
                continue;
            }
            if t == WORD_BREAK_SENTINEL {
                p2 = WORD_PAD_ID;
                p1 = WORD_PAD_ID;
                continue;
            }
            if p1 != WORD_BOS_ID && p1 != WORD_PAD_ID && p2 != WORD_PAD_ID && (p2 & 15) == shard {
                keys.push((p2, p1, t));
            }
            p2 = p1;
            p1 = t;
        }
        if p1 != WORD_BOS_ID
            && p1 != WORD_PAD_ID
            && p2 != WORD_PAD_ID
            && has_eos
            && (p2 & 15) == shard
        {
            keys.push((p2, p1, WORD_EOS_ID));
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

    let mut pos = 0;
    while pos < tri_raw.len() {
        let (w1, w2) = (tri_raw[pos].0, tri_raw[pos].1);
        let start = pos;
        let mut obs_sum = 0_u64;
        let mut n1_obs = 0_u64;
        let mut n2 = 0_u64;
        let mut n3 = 0_u64;
        while pos < tri_raw.len() && tri_raw[pos].0 == w1 && tri_raw[pos].1 == w2 {
            let c = tri_raw[pos].3;
            obs_sum += u64::from(c);
            match c {
                1 => n1_obs += 1,
                2 => n2 += 1,
                _ => n3 += 1,
            }
            pos += 1;
        }
        let ctx_key = (u64::from(w1) << 32) | u64::from(w2);
        let ctx_total = bi_map
            .get(&ctx_key)
            .map_or(obs_sum, |&(_, bc)| u64::from(bc).max(obs_sum));
        let n1 = n1_obs + ctx_total.saturating_sub(obs_sum);
        let denom = ctx_total.max(1) as f64;
        let gamma2 = ((tri_disc.d1 * n1 as f64 + tri_disc.d2 * n2 as f64 + tri_disc.d3 * n3 as f64)
            / denom)
            .clamp(1e-4, 0.99);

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
        if kept_contexts.contains(&key) && seen_bi.insert(key) {
            bigrams.push((*w1, *w2, *p_bi, 1.0));
        }
    }
    for &key in &kept_contexts {
        if seen_bi.insert(key) {
            let w1 = (key >> 32) as u32;
            let w2 = (key & 0xffff_ffff) as u32;
            let p_bi = bi_map.get(&key).map_or_else(
                || {
                    uni_bo.get(w1 as usize).copied().unwrap_or(1.0)
                        * uni_probs.get(w2 as usize).copied().unwrap_or(1e-8)
                },
                |&(p, _)| p,
            );
            bigrams.push((w1, w2, p_bi, 1.0));
        }
    }
    for (_, w1, w2, p_bi) in bi_scored {
        if bigrams.len() >= max_bi {
            break;
        }
        let key = (u64::from(w1) << 32) | u64::from(w2);
        if seen_bi.insert(key) {
            bigrams.push((w1, w2, p_bi, 1.0));
        }
    }
    drop(bi_map);
    drop(seen_bi);

    renormalize_after_pruning_u32(&uni_probs, &mut uni_bo, &mut bigrams, &mut trigrams);

    MknOutputsV2 {
        uni_probs,
        uni_bo,
        bigrams,
        trigrams,
    }
}

/// Strictly renormalizes `uni_bo` and every word bigram's `bi_bo` after Stolcke entropy pruning.
fn renormalize_after_pruning_u32(
    uni_probs: &[f64],
    uni_bo: &mut [f64],
    bigrams: &mut Vec<(u32, u32, f64, f64)>,
    trigrams: &mut Vec<(u32, u32, u32, f64)>,
) {
    let vocab_size = uni_probs.len();
    bigrams.sort_unstable_by_key(|&(w1, w2, _, _)| (w1, w2));
    bigrams.dedup_by_key(|b| (b.0, b.1));
    trigrams.sort_unstable_by_key(|&(w1, w2, w3, _)| (w1, w2, w3));
    trigrams.dedup_by_key(|t| (t.0, t.1, t.2));

    uni_bo.fill(1.0);
    let mut bi_norm_z = vec![1.0_f64; vocab_size];
    let mut pos = 0;
    while pos < bigrams.len() {
        let w1 = bigrams[pos].0;
        let start = pos;
        let mut sum_p_bi = 0.0_f64;
        let mut sum_p_uni = 0.0_f64;
        while pos < bigrams.len() && bigrams[pos].0 == w1 {
            let w2 = bigrams[pos].1;
            if w2 != WORD_BOS_ID && w2 != WORD_PAD_ID {
                sum_p_bi += bigrams[pos].2;
                sum_p_uni += uni_probs.get(w2 as usize).copied().unwrap_or(0.0);
            }
            pos += 1;
        }
        if sum_p_bi > 1.0 - 1e-4 {
            let scale = (1.0 - 1e-4) / sum_p_bi;
            for b in &mut bigrams[start..pos] {
                if b.1 != WORD_BOS_ID && b.1 != WORD_PAD_ID {
                    b.2 *= scale;
                }
            }
            sum_p_bi = 1.0 - 1e-4;
        }
        let rem_num = (1.0 - sum_p_bi).max(1e-6);
        let rem_den = (1.0 - sum_p_uni).max(1e-6);
        let alpha = (rem_num / rem_den).clamp(1e-6, 1.0);
        if (w1 as usize) < vocab_size {
            uni_bo[w1 as usize] = alpha;
            bi_norm_z[w1 as usize] = sum_p_bi + alpha * (1.0 - sum_p_uni).max(0.0);
        }
    }

    let mut kept_bi_idx: HashMap<u64, usize> = HashMap::with_capacity(bigrams.len());
    for (idx, b) in bigrams.iter_mut().enumerate() {
        b.3 = 1.0;
        kept_bi_idx.insert((u64::from(b.0) << 32) | u64::from(b.1), idx);
    }

    let mut pos = 0;
    while pos < trigrams.len() {
        let (w1, w2) = (trigrams[pos].0, trigrams[pos].1);
        let start = pos;
        let mut sum_p_tri = 0.0_f64;
        let mut sum_p_bo = 0.0_f64;
        while pos < trigrams.len() && trigrams[pos].0 == w1 && trigrams[pos].1 == w2 {
            let w3 = trigrams[pos].2;
            sum_p_tri += trigrams[pos].3;
            let w23_key = (u64::from(w2) << 32) | u64::from(w3);
            let p_bi_eval = kept_bi_idx
                .get(&w23_key)
                .map(|&idx| bigrams[idx].2)
                .unwrap_or_else(|| {
                    uni_bo.get(w2 as usize).copied().unwrap_or(1.0)
                        * uni_probs.get(w3 as usize).copied().unwrap_or(1e-8)
                });
            sum_p_bo += p_bi_eval;
            pos += 1;
        }
        if sum_p_tri > 1.0 - 1e-4 {
            let scale = (1.0 - 1e-4) / sum_p_tri;
            for t in &mut trigrams[start..pos] {
                t.3 *= scale;
            }
            sum_p_tri = 1.0 - 1e-4;
        }
        let z_w2 = bi_norm_z.get(w2 as usize).copied().unwrap_or(1.0);
        let rem_num = (1.0 - sum_p_tri).max(1e-6);
        let rem_den = (z_w2 - sum_p_bo).max(1e-6);
        let alpha2 = (rem_num / rem_den).clamp(1e-6, 1.0);
        let ctx_key = (u64::from(w1) << 32) | u64::from(w2);
        if let Some(&bi_idx) = kept_bi_idx.get(&ctx_key) {
            bigrams[bi_idx].3 = alpha2;
        }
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
        let mut last_was_han = false;
        while i < line_chars.len() {
            let ch = line_chars[i];
            if !is_han(ch) {
                if last_was_han {
                    if non_han_closes_sentence(&line_chars, i) {
                        file_words.push(WORD_EOS_SENTINEL);
                        file_chars.push(EOS_SENTINEL);
                    } else {
                        file_words.push(WORD_BREAK_SENTINEL);
                        file_chars.push(BREAK_SENTINEL);
                    }
                    last_was_han = false;
                }
                i += 1;
                continue;
            }
            last_was_han = true;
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
        if last_was_han {
            file_words.push(WORD_EOS_SENTINEL);
            file_chars.push(EOS_SENTINEL);
        }
    }

    for _ in 0..repeat.max(1) {
        word_stream.extend_from_slice(&file_words);
        char_stream.extend_from_slice(&file_chars);
    }
    Ok(())
}

fn is_lexicon_prior_glue_edge(ch: char) -> bool {
    is_clause_final_modal_clitic(ch)
        || matches!(
            ch,
            '的' | '地'
                | '得'
                | '了'
                | '着'
                | '过'
                | '把'
                | '被'
                | '在'
                | '从'
                | '向'
                | '对'
                | '和'
                | '与'
                | '或'
                | '而'
                | '但'
                | '其'
                | '不'
                | '只'
                | '该'
                | '应'
                | '须'
                | '哪'
                | '谁'
                | '这'
                | '那'
                | '个'
                | '些'
                | '又'
                | '很'
                | '太'
                | '都'
                | '就'
                | '也'
                | '还'
                | '再'
                | '先'
                | '能'
                | '会'
                | '要'
                | '可'
                | '别'
                | '没'
                | '刚'
                | '才'
        )
}

fn load_lexicon_priors(
    path: &Path,
    word_to_id: &HashMap<&str, u32>,
    char_map: &HashMap<char, u16>,
) -> io::Result<(HashMap<u32, f64>, HashMap<(u16, u16), f64>)> {
    let mut word_priors: HashMap<u32, f64> = HashMap::new();
    let mut char_pair_priors: HashMap<(u16, u16), f64> = HashMap::new();
    let file = File::open(path)?;
    for line_res in BufReader::with_capacity(1024 * 1024, file).lines() {
        let line = line_res?;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut cols = line.split('\t');
        let Some(_py) = cols.next() else { continue };
        let Some(term) = cols.next() else { continue };
        let Some(w_str) = cols.next() else { continue };
        let role = cols.next().unwrap_or("trusted");
        if role != "trusted" {
            continue;
        }
        let Ok(w) = w_str.parse::<f64>() else {
            continue;
        };
        if !w.is_finite() || w < 12_000.0 {
            continue;
        }
        let mut chars = term.chars();
        let (Some(c0), Some(c1), None) = (chars.next(), chars.next(), chars.next()) else {
            continue;
        };
        if !is_han(c0) || !is_han(c1) {
            continue;
        }
        if is_lexicon_prior_glue_edge(c0) || is_lexicon_prior_glue_edge(c1) {
            continue;
        }
        // Strictly align priors with the audited lm-vocab so rejected terms (TW variants,
        // bound substrings, profanity, demoted glue) can never leak into char_pair_priors.
        let Some(&wid) = word_to_id.get(term) else {
            continue;
        };
        word_priors
            .entry(wid)
            .and_modify(|cur| *cur = cur.max(w))
            .or_insert(w);
        // Keep synthetic V+好 (< 50k) out of char-bigram prior floor so homophone guards stay strict.
        if c1 == '好' && w < 50_000.0 {
            continue;
        }
        if let (Some(&id0), Some(&id1)) = (char_map.get(&c0), char_map.get(&c1)) {
            char_pair_priors
                .entry((id0, id1))
                .and_modify(|cur| *cur = cur.max(w))
                .or_insert(w);
        }
    }
    Ok((word_priors, char_pair_priors))
}

#[cfg(test)]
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
    run_with_lexicon_prior(
        corpus_path,
        vocab_path,
        output_path,
        chat_corpus,
        chat_repeat,
        None,
        max_word_vocab,
        max_word_bi,
        max_word_tri,
        max_char_bi,
        max_char_tri,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_with_lexicon_prior(
    corpus_path: &Path,
    vocab_path: &Path,
    output_path: &Path,
    chat_corpus: Option<PathBuf>,
    chat_repeat: usize,
    lexicon_prior: Option<PathBuf>,
    max_word_vocab: usize,
    max_word_bi: usize,
    max_word_tri: usize,
    max_char_bi: usize,
    max_char_tri: usize,
) -> io::Result<()> {
    let started = Instant::now();
    let vocab_cap = max_word_vocab.clamp(4, 4_000_000);
    let mut word_list: Vec<String> = vec![
        "<unk>".to_owned(),
        "<s>".to_owned(),
        "</s>".to_owned(),
        "<pad>".to_owned(),
    ];
    let mut seen_words: HashSet<String> = word_list.iter().cloned().collect();
    let mut char_map: HashMap<char, u16> = HashMap::new();
    let mut char_list: Vec<char> = vec!['\0', '\x01', '\x02', '\x03'];
    char_map.insert('\0', UNK_ID);
    char_map.insert('\x01', BOS_ID);
    char_map.insert('\x02', EOS_ID);
    char_map.insert('\x03', PAD_ID);

    let mut max_word_chars = 1_usize;
    for line in BufReader::new(File::open(vocab_path)?).lines() {
        let w = line?;
        let t = w.trim();
        if t.is_empty() || matches!(t, "<unk>" | "<s>" | "<bos>" | "</s>" | "<eos>" | "<pad>") {
            continue;
        }
        for c in t.chars() {
            if is_han(c) && !char_map.contains_key(&c) && char_list.len() < 16380 {
                let id = char_list.len() as u16;
                char_map.insert(c, id);
                char_list.push(c);
            }
        }
        if word_list.len() < vocab_cap && seen_words.insert(t.to_owned()) {
            max_word_chars = max_word_chars.max(t.chars().count());
            word_list.push(t.to_owned());
        }
    }
    drop(seen_words);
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

    let (word_priors, char_pair_priors) = if let Some(prior_path) = lexicon_prior.as_deref() {
        let loaded = load_lexicon_priors(prior_path, &word_to_id, &char_map)?;
        eprintln!(
            "Loaded lexicon priors from {}: word_2c={} char_pair_2c={}",
            prior_path.display(),
            loaded.0.len(),
            loaded.1.len()
        );
        loaded
    } else {
        (HashMap::new(), HashMap::new())
    };

    let word_mkn = train_mkn_word_v2_with_priors(
        word_list.len(),
        &word_stream,
        3,
        3,
        max_word_bi,
        max_word_tri,
        &word_priors,
    );
    drop(word_stream);
    eprintln!(
        "Word MKN V2 ready in {:.2}s: bi={} tri={}",
        started.elapsed().as_secs_f64(),
        word_mkn.bigrams.len(),
        word_mkn.trigrams.len()
    );

    let char_mkn = train_mkn_level_with_priors(
        char_list.len(),
        &char_stream,
        3,
        4,
        max_char_bi,
        max_char_tri,
        &char_pair_priors,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn eval_bi_u16(out: &MknOutputs, w1: u16, w2: u16) -> f64 {
        if let Some(&(_, _, p, _)) = out.bigrams.iter().find(|b| b.0 == w1 && b.1 == w2) {
            p
        } else {
            out.uni_bo[usize::from(w1)] * out.uni_probs[usize::from(w2)]
        }
    }

    fn eval_tri_u16(out: &MknOutputs, w1: u16, w2: u16, w3: u16) -> f64 {
        if let Some(&(_, _, _, p)) = out
            .trigrams
            .iter()
            .find(|t| t.0 == w1 && t.1 == w2 && t.2 == w3)
        {
            p
        } else {
            let bo2 = out
                .bigrams
                .iter()
                .find(|b| b.0 == w1 && b.1 == w2)
                .map_or(1.0, |b| b.3);
            bo2 * eval_bi_u16(out, w2, w3)
        }
    }

    fn eval_bi_u32(out: &MknOutputsV2, w1: u32, w2: u32) -> f64 {
        if let Some(&(_, _, p, _)) = out.bigrams.iter().find(|b| b.0 == w1 && b.1 == w2) {
            p
        } else {
            out.uni_bo[w1 as usize] * out.uni_probs[w2 as usize]
        }
    }

    fn eval_tri_u32(out: &MknOutputsV2, w1: u32, w2: u32, w3: u32) -> f64 {
        if let Some(&(_, _, _, p)) = out
            .trigrams
            .iter()
            .find(|t| t.0 == w1 && t.1 == w2 && t.2 == w3)
        {
            p
        } else {
            let bo2 = out
                .bigrams
                .iter()
                .find(|b| b.0 == w1 && b.1 == w2)
                .map_or(1.0, |b| b.3);
            bo2 * eval_bi_u32(out, w2, w3)
        }
    }

    #[test]
    fn stolcke_pruning_renormalizes_uni_bo_and_bi_bo_for_char_and_word_levels() {
        // Vocab size 16: 0=UNK, 1=BOS, 2=EOS, 3=PAD, 4..15=real tokens.
        // Construct diverse sentences so many bigrams/trigrams are pruned away by tight caps.
        let vocab_size = 16_usize;
        let mut char_tokens = Vec::<u16>::new();
        let mut word_tokens = Vec::<u32>::new();
        let patterns: &[&[u16]] = &[
            &[4, 5, 6, 7],
            &[4, 5, 8, 9],
            &[4, 5, 10, 11],
            &[4, 6, 7, 12],
            &[4, 7, 13, 14],
            &[4, 8, 14, 15],
            &[5, 6, 9, 10],
            &[5, 11, 12, 13],
            &[6, 7, 8, 15],
            &[7, 8, 9, 4],
            &[10, 11, 12, 5],
            &[12, 13, 14, 6],
        ];
        for (idx, pat) in patterns.iter().enumerate() {
            let reps = if idx < 3 { 40 } else { 8 };
            for _ in 0..reps {
                for &t in *pat {
                    char_tokens.push(t);
                    word_tokens.push(u32::from(t));
                }
                char_tokens.push(EOS_SENTINEL);
                word_tokens.push(WORD_EOS_SENTINEL);
            }
        }

        // Aggressive pruning: keep only 12 bigrams and 6 trigrams so >70% of n-grams drop to backoff.
        let c_out = train_mkn_level(vocab_size, &char_tokens, 2, 2, 12, 6);
        let w_out = train_mkn_word_v2(vocab_size, &word_tokens, 2, 2, 12, 6);

        // 0. Degenerate `(BOS, BOS, *)` trigrams and `(BOS, BOS)` anchors must never be emitted.
        assert!(
            c_out.trigrams.iter().all(|t| !(t.0 == BOS_ID && t.1 == BOS_ID)),
            "degenerate char (BOS, BOS, *) trigrams must not be emitted"
        );
        assert!(
            c_out.bigrams.iter().all(|b| !(b.0 == BOS_ID && b.1 == BOS_ID)),
            "dummy char (BOS, BOS) bigram must not be emitted"
        );
        assert!(
            w_out
                .trigrams
                .iter()
                .all(|t| !(t.0 == WORD_BOS_ID && t.1 == WORD_BOS_ID)),
            "degenerate word (BOS, BOS, *) trigrams must not be emitted"
        );
        assert!(
            w_out
                .bigrams
                .iter()
                .all(|b| !(b.0 == WORD_BOS_ID && b.1 == WORD_BOS_ID)),
            "dummy word (BOS, BOS) bigram must not be emitted"
        );

        // 1. Unigram probability mass sums to 1.0 over predicted tokens (excluding BOS/PAD).
        let c_uni_sum: f64 = c_out
            .uni_probs
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != usize::from(BOS_ID) && i != usize::from(PAD_ID))
            .map(|(_, &p)| p)
            .sum();
        assert!(
            (c_uni_sum - 1.0).abs() < 1e-9,
            "char uni sum drifted: {c_uni_sum}"
        );
        let w_uni_sum: f64 = w_out
            .uni_probs
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != WORD_BOS_ID as usize && i != WORD_PAD_ID as usize)
            .map(|(_, &p)| p)
            .sum();
        assert!(
            (w_uni_sum - 1.0).abs() < 1e-9,
            "word uni sum drifted: {w_uni_sum}"
        );

        // 2. Every char context `w1` sums to ~1.0 after pruning (no probability mass evaporation).
        for w1 in 0..vocab_size as u16 {
            if w1 == PAD_ID {
                continue;
            }
            let sum: f64 = (0..vocab_size as u16)
                .filter(|&w2| w2 != BOS_ID && w2 != PAD_ID)
                .map(|w2| eval_bi_u16(&c_out, w1, w2))
                .sum();
            assert!(
                (0.95..=1.01).contains(&sum),
                "char bigram mass for w1={w1} not normalized: sum={sum:.6}, uni_bo={:.6}",
                c_out.uni_bo[usize::from(w1)]
            );
        }

        // 3. Every kept char bigram `(w1, w2)` has `bi_bo == 1.0` when it has no kept trigrams,
        //    and sums to ~1.0 when it has kept trigrams.
        for &(w1, w2, _, bo2) in &c_out.bigrams {
            let has_tri = c_out.trigrams.iter().any(|t| t.0 == w1 && t.1 == w2);
            if !has_tri {
                assert!(
                    (bo2 - 1.0).abs() < 1e-12,
                    "pruned-trigram char context ({w1},{w2}) retained stale bi_bo={bo2}"
                );
            } else {
                let sum: f64 = (0..vocab_size as u16)
                    .filter(|&w3| w3 != BOS_ID && w3 != PAD_ID)
                    .map(|w3| eval_tri_u16(&c_out, w1, w2, w3))
                    .sum();
                assert!(
                    (0.95..=1.01).contains(&sum),
                    "char trigram mass for ({w1},{w2}) not normalized: sum={sum:.6}, bo2={bo2:.6}"
                );
            }
        }

        // 4. Same invariants for Word V2.
        for w1 in 0..vocab_size as u32 {
            if w1 == WORD_PAD_ID {
                continue;
            }
            let sum: f64 = (0..vocab_size as u32)
                .filter(|&w2| w2 != WORD_BOS_ID && w2 != WORD_PAD_ID)
                .map(|w2| eval_bi_u32(&w_out, w1, w2))
                .sum();
            assert!(
                (0.95..=1.01).contains(&sum),
                "word bigram mass for w1={w1} not normalized: sum={sum:.6}, uni_bo={:.6}",
                w_out.uni_bo[w1 as usize]
            );
        }
        for &(w1, w2, _, bo2) in &w_out.bigrams {
            let has_tri = w_out.trigrams.iter().any(|t| t.0 == w1 && t.1 == w2);
            if !has_tri {
                assert!(
                    (bo2 - 1.0).abs() < 1e-12,
                    "pruned-trigram word context ({w1},{w2}) retained stale bi_bo={bo2}"
                );
            } else {
                let sum: f64 = (0..vocab_size as u32)
                    .filter(|&w3| w3 != WORD_BOS_ID && w3 != WORD_PAD_ID)
                    .map(|w3| eval_tri_u32(&w_out, w1, w2, w3))
                    .sum();
                assert!(
                    (0.95..=1.01).contains(&sum),
                    "word trigram mass for ({w1},{w2}) not normalized: sum={sum:.6}, bo2={bo2:.6}"
                );
            }
        }
    }

    #[test]
    fn hybrid_train_writes_eos_closure_transitions_and_preserves_next_word_hygiene() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "cnime-hybrid-train-eos-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).expect("create temp dir");

        let vocab_path = tmp_dir.join("vocab.txt");
        let corpus_path = tmp_dir.join("corpus.txt");
        let out_path = tmp_dir.join("test-lm.bin");

        fs::write(
            &vocab_path,
            "方案\n方案\n改\n吧\n该\n把\n问题\n解决\n组成\n词\n此\n前\n后\n但\n是\n在\n",
        )
        .expect("write vocab");
        let mut corpus = String::new();
        for _ in 0..80 {
            corpus.push_str("方案改吧。\n");
            corpus.push_str("“方案改吧”\n");
            corpus.push_str("应该把API问题解决。\n");
            corpus.push_str("在Linux下把Rust问题解决。\n");
            corpus.push_str("但是，不能组成词。\n");
            corpus.push_str("此后问题解决。\n");
        }
        fs::write(&corpus_path, &corpus).expect("write corpus");

        run(
            &corpus_path,
            &vocab_path,
            &out_path,
            None,
            0,
            64,
            128,
            128,
            128,
            128,
        )
        .expect("train hybrid lm");

        let lm = HybridLanguageModel::open(&out_path).expect("open trained lm");
        assert!(lm.has_char_eos(), "char EOS token must be encoded");
        assert!(lm.has_word_eos(), "word EOS token must be encoded");
        assert_eq!(lm.char_eos_log_prob(""), None);
        assert_eq!(lm.char_eos_log_prob("API123"), None);
        assert_eq!(lm.word_eos_log_prob(&[]), None);
        assert_eq!(lm.word_eos_log_prob(&[String::new()]), None);

        let eos_gaiba = lm.char_eos_log_prob("方案改吧").expect("char eos");
        let eos_gaiba_bad = lm.char_eos_log_prob("应该把").expect("char eos");
        assert!(
            eos_gaiba > eos_gaiba_bad + 1.5,
            "modal tail '改吧' ({eos_gaiba:.3}) must strongly beat dangling '该把' ({eos_gaiba_bad:.3})"
        );

        let eos_ci_good = lm.char_eos_log_prob("组成词").expect("char eos");
        let eos_ci_bad = lm.char_eos_log_prob("组成此").expect("char eos");
        assert!(
            eos_ci_good > eos_ci_bad + 1.0,
            "sentence-final '组成词' ({eos_ci_good:.3}) must beat non-final '组成此' ({eos_ci_bad:.3})"
        );

        let w_eos_good = lm
            .word_eos_log_prob(&["方案".to_owned(), "改".to_owned(), "吧".to_owned()])
            .expect("word eos");
        let w_eos_bad = lm
            .word_eos_log_prob(&["该".to_owned(), "把".to_owned()])
            .expect("word eos");
        assert!(
            w_eos_good > w_eos_bad + 1.5,
            "word EOS for 方案|改|吧 ({w_eos_good:.3}) must beat 该|把 ({w_eos_bad:.3})"
        );

        // Mid-sentence ASCII/comma breaks (`把API`, `在Linux`, `但是，`) must NOT emit `<eos>` transitions!
        let eos_ba_ascii = lm.char_eos_log_prob("把").expect("char eos");
        let eos_zai_ascii = lm.char_eos_log_prob("在").expect("char eos");
        let eos_dan_comma = lm.char_eos_log_prob("但是").expect("char eos");
        assert!(
            eos_gaiba > eos_ba_ascii + 2.0,
            "mid-sentence '把API' must not poison P(<eos>|把): 改吧={eos_gaiba:.3}, 把={eos_ba_ascii:.3}"
        );
        assert!(
            eos_gaiba > eos_zai_ascii + 2.0,
            "mid-sentence '在Linux' must not poison P(<eos>|在): 改吧={eos_gaiba:.3}, 在={eos_zai_ascii:.3}"
        );
        assert!(
            eos_gaiba > eos_dan_comma + 2.0,
            "mid-sentence '但是，' must not poison P(<eos>|但是): 改吧={eos_gaiba:.3}, 但是={eos_dan_comma:.3}"
        );

        // Next-word recall must never emit special control tokens (`</s>`, `<pad>`, `\x02`).
        let next = lm.predict_next_words(None, "方案", 10);
        assert!(
            next.iter()
                .all(|c| !c.text.contains('<') && !c.text.contains('\x02') && !c.text.contains('\x03')),
            "special tokens leaked into predict_next_words: {next:?}"
        );

        // Mid-sentence ASCII/comma breaks (`在Linux下`, `把API问题`) must NOT fabricate `<bos>`
        // bigrams for the resumed fragment (`下`, `问题`).
        let (bos_fang, _) = lm.char_continuation_score("", "方");
        let (bos_wen, _) = lm.char_continuation_score("", "问");
        assert!(
            bos_fang > bos_wen + 1.5,
            "true BOS '方' ({bos_fang:.3}) must strongly beat post-ASCII '问' ({bos_wen:.3})"
        );

        // Release the mmap handle before removing the directory on Windows.
        drop(lm);
        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn lexicon_prior_eliminates_zero_count_poison_and_oov_cliff_with_mass_conservation() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "cnime-hybrid-train-prior-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).expect("create temp dir");

        let vocab_path = tmp_dir.join("vocab.txt");
        let corpus_path = tmp_dir.join("corpus.txt");
        let prior_path = tmp_dir.join("prior.tsv");
        let out_no_prior = tmp_dir.join("no-prior.bin");
        let out_with_prior = tmp_dir.join("with-prior.bin");

        fs::write(
            &vocab_path,
            "智能\n驾车\n智驾\n制假\n提测\n体测\n该把\n哪驾\n智\n驾\n制\n假\n提\n测\n体\n该\n把\n哪\n",
        )
        .expect("write vocab");
        let mut corpus = String::new();
        for _ in 0..120 {
            corpus.push_str("智能系统很好。\n");
            corpus.push_str("驾车出行安全。\n");
            corpus.push_str("提出问题测试。\n");
            corpus.push_str("体测成绩不错。\n");
            corpus.push_str("哪个系统好。\n");
        }
        for _ in 0..15 {
            corpus.push_str("严厉打击制假。\n");
        }
        fs::write(&corpus_path, &corpus).expect("write corpus");

        // High-weight Trusted 2-char modern words `智驾` (0 hits) & `提测` (0 hits), plus:
        // - blocked recall_only/glue `该把` & interrogative-glue `哪驾`
        // - out-of-vocab Trusted `体驾` (not in vocab.txt -> must NOT leak into char_pair_priors!)
        fs::write(
            &prior_path,
            "zhi jia\t智驾\t67914.0\ttrusted\n\
             ti ce\t提测\t45000.0\ttrusted\n\
             zhi jia\t制假\t12595.0\ttrusted\n\
             ti jia\t体驾\t50000.0\ttrusted\n\
             na jia\t哪驾\t50000.0\ttrusted\n\
             gai ba\t该把\t25000.0\trecall_only\n\
             gai ba\t该把\t25000.0\ttrusted\n",
        )
        .expect("write prior");

        run_with_lexicon_prior(
            &corpus_path,
            &vocab_path,
            &out_no_prior,
            None,
            0,
            None,
            64,
            128,
            128,
            128,
            128,
        )
        .expect("train without prior");
        run_with_lexicon_prior(
            &corpus_path,
            &vocab_path,
            &out_with_prior,
            None,
            0,
            Some(prior_path),
            64,
            128,
            128,
            128,
            128,
        )
        .expect("train with prior");

        let lm_no = HybridLanguageModel::open(&out_no_prior).expect("open no-prior");
        let lm_yes = HybridLanguageModel::open(&out_with_prior).expect("open with-prior");

        // 1. Even without prior, zero-count vocab word `智驾` must NOT collapse to -18.421 poison.
        let uni_no = lm_no
            .single_word_unigram_log_prob("智驾")
            .expect("智驾 in vocab");
        assert!(
            uni_no > -16.5,
            "smoothed zero-count word unigram must not hit -18.421 poison, got {uni_no:.3}"
        );

        // 2. With lexicon prior, zero-count high-weight Trusted 2-char words (`智驾`, `提测`) gain
        //    both smoothed word unigram and bounded intra-word char-bigram support (eliminating
        //    the OOV backoff cliff), while well-attested `制假` (15 >= 10 hits) stays untouched.
        let (lp_zj_no, _) = lm_no.char_continuation_score("", "智驾");
        let (lp_zj_yes, _) = lm_yes.char_continuation_score("", "智驾");
        assert!(
            lp_zj_yes > lp_zj_no + 0.5,
            "lexicon prior must lift corpus-unseen high-weight 智驾 out of OOV cliff: no={lp_zj_no:.3}, yes={lp_zj_yes:.3}"
        );
        let (lp_tc_no, _) = lm_no.char_continuation_score("", "提测");
        let (lp_tc_yes, _) = lm_yes.char_continuation_score("", "提测");
        assert!(
            lp_tc_yes > lp_tc_no + 0.5,
            "lexicon prior must lift corpus-unseen high-weight 提测 out of OOV cliff: no={lp_tc_no:.3}, yes={lp_tc_yes:.3}"
        );

        // 3. Glue-edge words (`该把`, `哪驾`) and out-of-vocab words (`体驾`) must NOT receive
        //    a char-bigram prior lift even if marked trusted with high weight.
        for blocked in ["该把", "哪驾", "体驾"] {
            let (lp_no, _) = lm_no.char_continuation_score("", blocked);
            let (lp_yes, _) = lm_yes.char_continuation_score("", blocked);
            assert!(
                (lp_yes - lp_no).abs() < 0.15,
                "blocked/OOV word {blocked} must not receive lexicon prior lift: no={lp_no:.3}, yes={lp_yes:.3}"
            );
        }

        // 4. Verify probability mass conservation (`sum == 1.0`) on char level with injected priors.
        let vocab_size = 12_usize;
        let mut c_toks = Vec::<u16>::new();
        for _ in 0..40 {
            c_toks.extend_from_slice(&[4, 5, 6, 7, EOS_SENTINEL]);
            c_toks.extend_from_slice(&[4, 8, 9, 10, EOS_SENTINEL]);
            c_toks.extend_from_slice(&[5, 9, 11, EOS_SENTINEL]);
        }
        let mut c_priors = HashMap::new();
        c_priors.insert((4_u16, 11_u16), 60_000.0); // unseen pair
        c_priors.insert((6_u16, 10_u16), 30_000.0); // unseen pair
        let c_out = train_mkn_level_with_priors(vocab_size, &c_toks, 2, 2, 32, 16, &c_priors);
        for w1 in 0..vocab_size as u16 {
            if w1 == PAD_ID {
                continue;
            }
            let sum: f64 = (0..vocab_size as u16)
                .filter(|&w2| w2 != BOS_ID && w2 != PAD_ID)
                .map(|w2| eval_bi_u16(&c_out, w1, w2))
                .sum();
            assert!(
                (0.95..=1.01).contains(&sum),
                "char bigram mass drifted with priors for w1={w1}: sum={sum:.6}"
            );
        }

        drop(lm_no);
        drop(lm_yes);
        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
