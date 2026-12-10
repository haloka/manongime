use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;

use ime_pinyin::{T9EdgeKind, T9Graph, T9SidebarItem, T9Weights};

use crate::{
    Candidate, CandidateResolution, CandidateResolutionKind, CandidateScoreKind,
    IncrementalDecoder, Lexicon, LexiconLayerRole, MAX_EDGE_CANDIDATES, MAX_GUIDED_SYLLABLES,
    MAX_TOP_K, MULTI_SYLLABLE_REWARD, WORD_COST, compare_candidate, extra_segmentation_cost,
    stable_candidate_id,
};

const T9_LOCKED_BEAM_WIDTH: usize = 8;
const T9_LANE_A_BEAM_WIDTH: usize = 20;
const T9_LANE_A_PRUNED_HEAD_WIDTH: usize = 8;
const T9_LANE_C_BEAM_WIDTH: usize = 16;
const T9_HEAD_PRUNE_THRESHOLD_DIGITS: usize = 14;
const T9_HEAD_KEEP_TAIL_DIGITS: usize = 8;

#[derive(Clone, Debug, PartialEq)]
pub struct T9PathChoice {
    pub syllables: Vec<String>,
    pub penalty: f32,
    pub score: f32,
    pub syllable_raw_ends: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct T9Resolution {
    pub resolution: Option<CandidateResolution>,
    pub recall_candidates: Vec<Candidate>,
    pub prefix_candidates: Vec<(Candidate, usize)>,
    pub path_penalties: BTreeMap<String, f32>,
    pub sidebar: Vec<T9SidebarItem>,
    pub consumed_digits_bytes: usize,
}

#[derive(Clone, Debug)]
struct T9DpState {
    syl_ids: Vec<u16>,
    syllables: Vec<String>,
    raw_ends: Vec<usize>,
    cum_scores: [f32; 4],
    penalty: f32,
    prior_sum: f32,
    init_mask: u32,
    dp_lone: [u8; 4],
    dp_abbr: [u8; 4],
}

impl T9DpState {
    fn base_score(&self) -> f32 {
        self.cum_scores[0] - self.penalty + self.prior_sum
    }

    fn score_with_min(&self, min_syls: usize) -> f32 {
        self.base_score() - extra_segmentation_cost(self.syllables.len(), min_syls)
    }

    const fn used_initial(&self) -> bool {
        self.init_mask != 0
    }

    const fn lone_initials(&self) -> u8 {
        self.dp_lone[0]
    }

    const fn abbr_words(&self) -> u8 {
        self.dp_abbr[0]
    }
}

type PeekCache = HashMap<([u16; 4], u8), Option<(f32, bool)>>;

impl Lexicon {
    fn peek_top_weight_cached(
        &self,
        cache: &mut PeekCache,
        ids: &[u16],
    ) -> io::Result<Option<(f32, bool)>> {
        if ids.is_empty() || ids.len() > 4 {
            return Ok(None);
        }
        let mut key_arr = [0_u16; 4];
        key_arr[..ids.len()].copy_from_slice(ids);
        let key = (key_arr, ids.len() as u8);
        if let Some(&hit) = cache.get(&key) {
            return Ok(hit);
        }
        let val = self.v5.peek_top_weight(self.storage.bytes(), ids)?;
        cache.insert(key, val);
        Ok(val)
    }

    #[allow(clippy::too_many_arguments)]
    fn advance_t9_state(
        &self,
        cache: &mut PeekCache,
        prev: &T9DpState,
        syllable: String,
        syl_id: u16,
        raw_end: usize,
        edge_penalty: f32,
        edge_prior: f32,
        weights: T9Weights,
        is_init: bool,
    ) -> io::Result<T9DpState> {
        let prev_len = prev.syl_ids.len();
        let max_span = self.metadata.max_key_syllables.clamp(1, 4).min(prev_len + 1);
        let mut best_lex = prev.cum_scores[0] - WORD_COST - 6.0;
        let mut best_span = 1_usize;
        let mut ids_buf = [0_u16; 4];

        for span in 1..=max_span {
            let prefix_take = span - 1;
            let start_idx = prev_len - prefix_take;
            ids_buf[..prefix_take].copy_from_slice(&prev.syl_ids[start_idx..]);
            ids_buf[prefix_take] = syl_id;
            if let Some((weight, trusted)) = self.peek_top_weight_cached(cache, &ids_buf[..span])? {
                #[cfg(feature = "calibration")]
                let reward = self.multi_syllable_reward;
                #[cfg(not(feature = "calibration"))]
                let reward = MULTI_SYLLABLE_REWARD;
                let base_cum = prev.cum_scores[span - 1];
                let trust_adj = if trusted { 0.35 } else { -0.8 };
                let cand_lex = base_cum
                    + weight.max(0.0001).ln()
                    + reward * span.saturating_sub(1) as f32
                    - WORD_COST
                    + trust_adj;
                if cand_lex > best_lex {
                    best_lex = cand_lex;
                    best_span = span;
                }
            }
        }

        let new_init_mask = if is_init && prev_len < 32 {
            prev.init_mask | (1_u32 << prev_len)
        } else {
            prev.init_mask
        };
        let (next_lone, next_abbr) = if best_span == 1 {
            (
                prev.dp_lone[0].saturating_add(u8::from(is_init)),
                prev.dp_abbr[0],
            )
        } else {
            let span_start = prev_len + 1 - best_span;
            let span_mask = if best_span >= 32 {
                u32::MAX
            } else {
                ((1_u32 << best_span) - 1) << span_start
            };
            let span_has_init = (new_init_mask & span_mask) != 0;
            (
                prev.dp_lone[best_span - 1],
                prev.dp_abbr[best_span - 1].saturating_add(u8::from(span_has_init)),
            )
        };

        let mut next_syl_ids = prev.syl_ids.clone();
        next_syl_ids.push(syl_id);
        let mut next_syllables = prev.syllables.clone();
        next_syllables.push(syllable);
        let mut next_raw_ends = prev.raw_ends.clone();
        next_raw_ends.push(raw_end);
        Ok(T9DpState {
            syl_ids: next_syl_ids,
            syllables: next_syllables,
            raw_ends: next_raw_ends,
            cum_scores: [
                best_lex,
                prev.cum_scores[0],
                prev.cum_scores[1],
                prev.cum_scores[2],
            ],
            penalty: prev.penalty + edge_penalty,
            prior_sum: prev.prior_sum + weights.w_prior_scale * edge_prior,
            init_mask: new_init_mask,
            dp_lone: [next_lone, prev.dp_lone[0], prev.dp_lone[1], prev.dp_lone[2]],
            dp_abbr: [next_abbr, prev.dp_abbr[0], prev.dp_abbr[1], prev.dp_abbr[2]],
        })
    }

    fn expand_locked_t9_states(
        &self,
        cache: &mut PeekCache,
        locked_syllables: &[String],
        weights: T9Weights,
    ) -> io::Result<Vec<T9DpState>> {
        let mut states = vec![T9DpState {
            syl_ids: Vec::new(),
            syllables: Vec::new(),
            raw_ends: Vec::new(),
            cum_scores: [0.0; 4],
            penalty: 0.0,
            prior_sum: 0.0,
            init_mask: 0,
            dp_lone: [0; 4],
            dp_abbr: [0; 4],
        }];
        let mut locked_applied = 0_usize;
        for token in locked_syllables {
            let clean = token.trim().to_ascii_lowercase();
            if clean.is_empty() {
                continue;
            }
            if locked_applied >= MAX_GUIDED_SYLLABLES {
                break;
            }
            locked_applied += 1;
            let mut choices: Vec<(String, u16, f32, f32, bool)> = Vec::new();
            if self.pinyin.contains(&clean)
                && let Some(sid) = self.v5.syllable_id(&clean)
            {
                let prior = self.pinyin.t9().prior_for_syllable(&clean);
                choices.push((clean, sid, 0.0, prior, false));
            } else if matches!(clean.as_str(), "zh" | "ch" | "sh")
                || (clean.len() == 1 && clean.as_bytes()[0].is_ascii_lowercase())
            {
                let penalty = if clean.len() == 2 {
                    weights.w_bi_init
                } else {
                    weights.w_single_init
                };
                let mut candidates = Vec::<(f32, String, u16, f32)>::new();
                for (idx, syl) in self.v5.syllables.iter().enumerate() {
                    if syl.starts_with(&clean) && self.pinyin.contains(syl) {
                        let sid = idx as u16;
                        let prior = self.pinyin.t9().prior_for_syllable(syl);
                        let lex_w = self
                            .peek_top_weight_cached(cache, &[sid])?
                            .map_or(0.0, |(w, _)| w.max(1.0).ln());
                        candidates.push((prior * 1.5 + 0.35 * lex_w, syl.clone(), sid, prior));
                    }
                }
                candidates.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                candidates.truncate(4);
                for (_, syl, sid, prior) in candidates {
                    choices.push((syl, sid, penalty, prior, true));
                }
            }
            if choices.is_empty() {
                return Ok(Vec::new());
            }
            let mut next_states = Vec::new();
            for state in &states {
                if state.syllables.len() >= MAX_GUIDED_SYLLABLES {
                    continue;
                }
                for (syl, sid, pen, prior, is_init) in &choices {
                    next_states.push(self.advance_t9_state(
                        cache,
                        state,
                        syl.clone(),
                        *sid,
                        0,
                        *pen,
                        *prior,
                        weights,
                        *is_init,
                    )?);
                }
            }
            let min_s = next_states
                .iter()
                .map(|s| s.syllables.len())
                .min()
                .unwrap_or(0);
            truncate_two_stratum(&mut next_states, min_s, T9_LOCKED_BEAM_WIDTH);
            states = next_states;
            if states.is_empty() {
                break;
            }
        }
        Ok(states)
    }

    pub fn select_t9_paths(
        &self,
        locked_syllables: &[String],
        graph: Option<&T9Graph>,
        weights: T9Weights,
        max_paths: usize,
    ) -> io::Result<(Vec<T9PathChoice>, usize)> {
        if max_paths == 0 {
            return Ok((Vec::new(), 0));
        }
        let mut cache = PeekCache::new();
        let initial = self.expand_locked_t9_states(&mut cache, locked_syllables, weights)?;
        if initial.is_empty() {
            return Ok((Vec::new(), 0));
        }

        let Some(graph) = graph else {
            let min_s = initial
                .iter()
                .map(|s| s.syllables.len())
                .min()
                .unwrap_or(0);
            let mut paths = states_to_choices(initial, min_s);
            finalize_path_choices(&mut paths, max_paths);
            return Ok((paths, 0));
        };

        let n = graph.digit_len();
        if n == 0 {
            return Ok((Vec::new(), 0));
        }
        let initial_min_syls = initial
            .iter()
            .map(|s| s.syllables.len())
            .min()
            .unwrap_or(0);

        // --- Lane A: Pure FullSyllable DP with two-stratum minimal-syllable reservation ---
        let mut min_syls_a = vec![usize::MAX; n + 1];
        min_syls_a[0] = initial_min_syls;
        for pos in 0..n {
            if min_syls_a[pos] == usize::MAX {
                continue;
            }
            let next_m = min_syls_a[pos] + 1;
            for edge in graph.edges_at(pos) {
                if edge.kind == T9EdgeKind::FullSyllable
                    && self.v5.syllable_id(&edge.syllable).is_some()
                    && next_m < min_syls_a[edge.end_digit]
                {
                    min_syls_a[edge.end_digit] = next_m;
                }
            }
        }

        let mut lane_a_states = vec![Vec::<T9DpState>::new(); n + 1];
        lane_a_states[0] = initial.clone();
        for pos in 0..n {
            if lane_a_states[pos].is_empty() || min_syls_a[pos] == usize::MAX {
                continue;
            }
            let beam_limit = if n > T9_HEAD_PRUNE_THRESHOLD_DIGITS
                && pos + T9_HEAD_KEEP_TAIL_DIGITS <= n
            {
                T9_LANE_A_PRUNED_HEAD_WIDTH
            } else {
                T9_LANE_A_BEAM_WIDTH
            };
            truncate_two_stratum(&mut lane_a_states[pos], min_syls_a[pos], beam_limit);
            let frontier = lane_a_states[pos].clone();

            for state in &frontier {
                if state.syllables.len() >= MAX_GUIDED_SYLLABLES {
                    continue;
                }
                for edge in graph.edges_at(pos) {
                    if edge.kind != T9EdgeKind::FullSyllable {
                        continue;
                    }
                    let Some(sid) = self.v5.syllable_id(&edge.syllable) else {
                        continue;
                    };
                    let next_state = self.advance_t9_state(
                        &mut cache,
                        state,
                        edge.syllable.clone(),
                        sid,
                        edge.end_raw_byte,
                        edge.penalty,
                        edge.prior,
                        weights,
                        false,
                    )?;
                    lane_a_states[edge.end_digit].push(next_state);
                }
            }
        }
        if !lane_a_states[n].is_empty() && min_syls_a[n] != usize::MAX {
            truncate_two_stratum(&mut lane_a_states[n], min_syls_a[n], T9_LANE_A_BEAM_WIDTH);
        }

        // --- Lane B: Final TailCompletion extension from Lane A survivors ---
        let mut lane_b_states = Vec::<T9DpState>::new();
        for start in n.saturating_sub(6)..n {
            if lane_a_states[start].is_empty() {
                continue;
            }
            for edge in graph.edges_at(start) {
                if edge.end_digit != n || !matches!(edge.kind, T9EdgeKind::TailCompletion { .. }) {
                    continue;
                }
                let Some(sid) = self.v5.syllable_id(&edge.syllable) else {
                    continue;
                };
                for state in &lane_a_states[start] {
                    if state.syllables.len() >= MAX_GUIDED_SYLLABLES {
                        continue;
                    }
                    let next_state = self.advance_t9_state(
                        &mut cache,
                        state,
                        edge.syllable.clone(),
                        sid,
                        edge.end_raw_byte,
                        edge.penalty,
                        edge.prior,
                        weights,
                        false,
                    )?;
                    lane_b_states.push(next_state);
                }
            }
        }
        let lane_b_min = lane_b_states
            .iter()
            .map(|s| s.syllables.len())
            .min()
            .unwrap_or(1);
        truncate_two_stratum(&mut lane_b_states, lane_b_min, T9_LANE_A_BEAM_WIDTH);

        // --- Lane C: Word-evidenced Jianpin Initials ---
        let run_lane_c = (lane_a_states[n].is_empty() && lane_b_states.is_empty()) || n <= 6;
        let mut lane_c_states = vec![Vec::<T9DpState>::new(); n + 1];
        if run_lane_c {
            let mut min_syls_c = vec![usize::MAX; n + 1];
            min_syls_c[0] = initial_min_syls;
            for pos in 0..n {
                if min_syls_c[pos] == usize::MAX {
                    continue;
                }
                let next_m = min_syls_c[pos] + 1;
                for edge in graph.edges_at(pos) {
                    if !matches!(edge.kind, T9EdgeKind::TailCompletion { .. })
                        && self.v5.syllable_id(&edge.syllable).is_some()
                        && next_m < min_syls_c[edge.end_digit]
                    {
                        min_syls_c[edge.end_digit] = next_m;
                    }
                }
            }
            lane_c_states[0] = initial;
            for pos in 0..n {
                if lane_c_states[pos].is_empty() || min_syls_c[pos] == usize::MAX {
                    continue;
                }
                truncate_two_stratum(&mut lane_c_states[pos], min_syls_c[pos], T9_LANE_C_BEAM_WIDTH);
                let frontier = lane_c_states[pos].clone();
                for state in &frontier {
                    if state.syllables.len() >= MAX_GUIDED_SYLLABLES {
                        continue;
                    }
                    for edge in graph.edges_at(pos) {
                        if matches!(edge.kind, T9EdgeKind::TailCompletion { .. }) {
                            continue;
                        }
                        let Some(sid) = self.v5.syllable_id(&edge.syllable) else {
                            continue;
                        };
                        let is_init = matches!(
                            edge.kind,
                            T9EdgeKind::DigraphInitial | T9EdgeKind::SingleInitial
                        );
                        let next_state = self.advance_t9_state(
                            &mut cache,
                            state,
                            edge.syllable.clone(),
                            sid,
                            edge.end_raw_byte,
                            edge.penalty,
                            edge.prior,
                            weights,
                            is_init,
                        )?;
                        lane_c_states[edge.end_digit].push(next_state);
                    }
                }
            }
            if n >= 2 {
                lane_c_states[n].retain(|s| {
                    !s.used_initial()
                        || (s.abbr_words() >= 1 && s.lone_initials() <= s.abbr_words())
                });
            }
        }

        // --- Merge Lanes ---
        if !lane_a_states[n].is_empty() {
            let mut choices_a = states_to_choices(std::mem::take(&mut lane_a_states[n]), min_syls_a[n]);
            finalize_path_choices(&mut choices_a, max_paths.min(7));

            let mut out = choices_a;
            if !lane_b_states.is_empty() && out.len() < max_paths {
                let mut choices_b = states_to_choices(lane_b_states, lane_b_min);
                finalize_path_choices(&mut choices_b, max_paths);
                let cap_b = max_paths.min(out.len() + 2);
                extend_unique_choices(&mut out, choices_b, cap_b);
            }
            if n <= 6 && !lane_c_states[n].is_empty() && out.len() < max_paths {
                let init_only: Vec<T9DpState> = std::mem::take(&mut lane_c_states[n])
                    .into_iter()
                    .filter(|s| s.used_initial())
                    .collect();
                if !init_only.is_empty() {
                    let min_c = init_only
                        .iter()
                        .map(|s| s.syllables.len())
                        .min()
                        .unwrap_or(1);
                    let mut choices_c = states_to_choices(init_only, min_c);
                    finalize_path_choices(&mut choices_c, max_paths);
                    extend_unique_choices(&mut out, choices_c, max_paths);
                }
            }
            return Ok((out, graph.total_raw_bytes()));
        }

        if !lane_b_states.is_empty() {
            let mut out = states_to_choices(lane_b_states, lane_b_min);
            finalize_path_choices(&mut out, max_paths.min(7));
            if !lane_c_states[n].is_empty() && out.len() < max_paths {
                let min_c = lane_c_states[n]
                    .iter()
                    .map(|s| s.syllables.len())
                    .min()
                    .unwrap_or(1);
                let mut choices_c = states_to_choices(std::mem::take(&mut lane_c_states[n]), min_c);
                finalize_path_choices(&mut choices_c, 3);
                extend_unique_choices(&mut out, choices_c, max_paths);
            }
            return Ok((out, graph.total_raw_bytes()));
        }

        if !lane_c_states[n].is_empty() {
            let min_c = lane_c_states[n]
                .iter()
                .map(|s| s.syllables.len())
                .min()
                .unwrap_or(1);
            let mut out = states_to_choices(std::mem::take(&mut lane_c_states[n]), min_c);
            finalize_path_choices(&mut out, max_paths);
            return Ok((out, graph.total_raw_bytes()));
        }

        // Prefix fallback: longest partial digit offset reached by Lane A, else Lane C.
        if let Some(best_end) = (1..n).rev().find(|&pos| !lane_a_states[pos].is_empty()) {
            let m = min_syls_a[best_end].min(lane_a_states[best_end][0].syllables.len());
            let mut out = states_to_choices(std::mem::take(&mut lane_a_states[best_end]), m);
            finalize_path_choices(&mut out, max_paths);
            return Ok((out, graph.raw_end_for_digit(best_end)));
        }
        if let Some(best_end) = (1..n).rev().find(|&pos| !lane_c_states[pos].is_empty()) {
            let m = lane_c_states[best_end]
                .iter()
                .map(|s| s.syllables.len())
                .min()
                .unwrap_or(1);
            let mut out = states_to_choices(std::mem::take(&mut lane_c_states[best_end]), m);
            finalize_path_choices(&mut out, max_paths);
            return Ok((out, graph.raw_end_for_digit(best_end)));
        }
        Ok((Vec::new(), 0))
    }
}

fn truncate_two_stratum(states: &mut Vec<T9DpState>, min_syls: usize, limit: usize) {
    if states.is_empty() || limit == 0 {
        states.clear();
        return;
    }
    states.sort_by(|a, b| {
        b.score_with_min(min_syls)
            .total_cmp(&a.score_with_min(min_syls))
            .then_with(|| a.syllables.len().cmp(&b.syllables.len()))
            .then_with(|| a.syllables.cmp(&b.syllables))
    });
    let mut seen = BTreeSet::<Vec<u16>>::new();
    states.retain(|s| seen.insert(s.syl_ids.clone()));
    if states.len() <= limit {
        return;
    }

    let min_reserve = limit / 2;
    let mut selected = Vec::<T9DpState>::with_capacity(limit);
    let mut picked = vec![false; states.len()];
    for (idx, s) in states.iter().enumerate() {
        if selected.len() >= min_reserve {
            break;
        }
        if s.syllables.len() == min_syls {
            selected.push(s.clone());
            picked[idx] = true;
        }
    }
    for (idx, s) in states.iter().enumerate() {
        if selected.len() >= limit {
            break;
        }
        if !picked[idx] {
            selected.push(s.clone());
        }
    }
    selected.sort_by(|a, b| {
        b.score_with_min(min_syls)
            .total_cmp(&a.score_with_min(min_syls))
            .then_with(|| a.syllables.len().cmp(&b.syllables.len()))
            .then_with(|| a.syllables.cmp(&b.syllables))
    });
    *states = selected;
}

fn states_to_choices(states: Vec<T9DpState>, min_syls: usize) -> Vec<T9PathChoice> {
    states
        .into_iter()
        .map(|s| {
            let score = s.score_with_min(min_syls);
            T9PathChoice {
                syllables: s.syllables,
                penalty: s.penalty,
                score,
                syllable_raw_ends: s.raw_ends,
            }
        })
        .collect()
}

fn extend_unique_choices(out: &mut Vec<T9PathChoice>, extra: Vec<T9PathChoice>, cap: usize) {
    for choice in extra {
        if out.len() >= cap {
            break;
        }
        if !out.iter().any(|existing| existing.syllables == choice.syllables) {
            out.push(choice);
        }
    }
}

fn finalize_path_choices(paths: &mut Vec<T9PathChoice>, max_paths: usize) {
    paths.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.syllables.len().cmp(&b.syllables.len()))
            .then_with(|| a.syllables.cmp(&b.syllables))
    });
    let mut deduped = Vec::<T9PathChoice>::with_capacity(paths.len());
    let mut seen = BTreeSet::<Vec<String>>::new();
    for p in paths.drain(..) {
        if seen.insert(p.syllables.clone()) {
            deduped.push(p);
        }
    }
    if deduped.len() <= max_paths {
        *paths = deduped;
        return;
    }
    let primary_keep = max_paths.saturating_sub(2).min(5);
    let mut selected = Vec::<T9PathChoice>::with_capacity(max_paths);
    let mut used_indices = BTreeSet::<usize>::new();
    let mut seen_first_syl = BTreeSet::<String>::new();
    let mut seen_lens = BTreeSet::<usize>::new();

    for (idx, p) in deduped.iter().enumerate().take(primary_keep) {
        if let Some(first) = p.syllables.first() {
            seen_first_syl.insert(first.clone());
        }
        seen_lens.insert(p.syllables.len());
        selected.push(p.clone());
        used_indices.insert(idx);
    }
    for (idx, p) in deduped.iter().enumerate() {
        if selected.len() >= max_paths {
            break;
        }
        if used_indices.contains(&idx) {
            continue;
        }
        let new_first = p
            .syllables
            .first()
            .is_some_and(|s| !seen_first_syl.contains(s));
        let new_len = !seen_lens.contains(&p.syllables.len());
        if new_first || new_len {
            if let Some(first) = p.syllables.first() {
                seen_first_syl.insert(first.clone());
            }
            seen_lens.insert(p.syllables.len());
            selected.push(p.clone());
            used_indices.insert(idx);
        }
    }
    for (idx, p) in deduped.into_iter().enumerate() {
        if selected.len() >= max_paths {
            break;
        }
        if !used_indices.contains(&idx) {
            selected.push(p);
        }
    }
    *paths = selected;
}

impl IncrementalDecoder {
    /// Decodes a T9 composition `(locked_syllables, raw_digits)` in a single shared-frontier pass
    /// over Top-K competing syllable paths selected by `Lexicon::select_t9_paths`.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_t9(
        &mut self,
        lexicon: &Lexicon,
        locked_syllables: &[String],
        raw_digits: &str,
        top_k: usize,
        beam_width: usize,
        weights: T9Weights,
    ) -> io::Result<T9Resolution> {
        let trimmed_digits = raw_digits.trim();
        let has_digits = trimmed_digits.bytes().any(|b| (b'2'..=b'9').contains(&b));
        let graph = if has_digits {
            Some(
                lexicon
                    .pinyin
                    .t9()
                    .build_graph(trimmed_digits, weights)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?,
            )
        } else {
            None
        };

        let (selected_paths, consumed_digits_bytes) =
            lexicon.select_t9_paths(locked_syllables, graph.as_ref(), weights, 10)?;
        let base_sidebar = graph
            .as_ref()
            .map(|g| lexicon.pinyin.t9().sidebar_candidates(g))
            .unwrap_or_default();

        if selected_paths.is_empty() {
            return Ok(T9Resolution {
                resolution: None,
                recall_candidates: Vec::new(),
                prefix_candidates: Vec::new(),
                path_penalties: BTreeMap::new(),
                sidebar: base_sidebar,
                consumed_digits_bytes: 0,
            });
        }

        let mut path_penalties = BTreeMap::<String, f32>::new();
        let mut raw_paths = Vec::<Vec<String>>::with_capacity(selected_paths.len());
        let mut min_zero_pen_syls = None::<usize>;
        let mut min_any_syls = usize::MAX;
        for choice in &selected_paths {
            let key = choice.syllables.join(" ");
            path_penalties
                .entry(key)
                .and_modify(|p| *p = p.min(choice.penalty))
                .or_insert(choice.penalty);
            min_any_syls = min_any_syls.min(choice.syllables.len());
            if choice.penalty <= 0.01 {
                min_zero_pen_syls = Some(
                    min_zero_pen_syls
                        .map_or(choice.syllables.len(), |cur| cur.min(choice.syllables.len())),
                );
            }
            raw_paths.push(choice.syllables.clone());
        }
        let minimum_syllables = min_zero_pen_syls.unwrap_or(min_any_syls).max(1);

        let pool_k = top_k.max(32).min(MAX_TOP_K);
        let direct_candidates = lexicon.query_paths(&raw_paths, pool_k)?;
        // Single shared-frontier decode across all competing T9 paths using Lane-A minimum_syllables!
        let decoded_results = self.decode_paths_scored_with_min_syllables(
            lexicon,
            &raw_paths,
            pool_k,
            beam_width,
            true,
            false,
            minimum_syllables,
        )?;

        let mut combined = BTreeMap::<(String, String), (Candidate, f32)>::new();
        let mut insert_cand = |mut cand: Candidate, is_exact: bool| {
            let penalty = path_penalties.get(&cand.pinyin).copied().unwrap_or(0.0);
            let mut log_score = cand.base_log_score() as f32;
            if is_exact {
                let syl_cnt = cand.pinyin.split_ascii_whitespace().count();
                log_score -= extra_segmentation_cost(syl_cnt, minimum_syllables);
            }
            cand.weight = log_score;
            cand.score_kind = CandidateScoreKind::DecoderLogScore;
            let adj_score = log_score - penalty;
            let key = (cand.term.clone(), cand.pinyin.clone());
            match combined.get_mut(&key) {
                Some((cur_cand, cur_adj)) => {
                    if cur_cand.terms.len() == 1 && cand.terms.len() > 1 {
                        // Preserve whole-dictionary entry structure while keeping stronger score.
                        cur_cand.weight = cur_cand.weight.max(cand.weight);
                        *cur_adj = (*cur_adj).max(adj_score);
                    } else if adj_score > *cur_adj {
                        *cur_cand = cand;
                        *cur_adj = adj_score;
                    }
                }
                None => {
                    combined.insert(key, (cand, adj_score));
                }
            }
        };

        for cand in direct_candidates {
            insert_cand(cand, true);
        }
        for res in decoded_results {
            let cand = Candidate {
                stable_id: stable_candidate_id(&res.text, &res.pinyin),
                term: res.text,
                pinyin: res.pinyin,
                weight: res.score,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: res.lexical_coverage,
                terms: res.terms,
                term_pinyin: res.term_pinyin,
            };
            insert_cand(cand, false);
        }

        let mut ranked_entries = combined.into_values().collect::<Vec<_>>();
        ranked_entries.sort_by(|a, b| {
            b.1.total_cmp(&a.1)
                .then_with(|| compare_candidate(&a.0, &b.0))
        });

        let mut recall_candidates = Vec::<Candidate>::with_capacity(ranked_entries.len());
        let mut primary_candidates = Vec::<Candidate>::with_capacity(pool_k);
        let mut seen_terms = BTreeSet::<String>::new();
        for (cand, _) in ranked_entries {
            recall_candidates.push(cand.clone());
            if primary_candidates.len() < pool_k && seen_terms.insert(cand.term.clone()) {
                primary_candidates.push(cand);
            }
        }

        let all_direct_only = !primary_candidates.is_empty()
            && primary_candidates
                .iter()
                .take(4)
                .any(|c| c.terms.len() == 1);
        let resolution = (!primary_candidates.is_empty()).then_some(CandidateResolution {
            consumed_input_bytes: consumed_digits_bytes,
            candidates: primary_candidates.iter().take(top_k).cloned().collect(),
            kind: if all_direct_only && minimum_syllables <= 2 {
                CandidateResolutionKind::Exact
            } else {
                CandidateResolutionKind::Decoded
            },
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        });

        let locked_count = locked_syllables
            .iter()
            .filter(|s| !s.trim().is_empty())
            .count();
        let total_units = locked_count + consumed_digits_bytes;
        let prefix_candidates = collect_t9_prefix_candidates(
            lexicon,
            &selected_paths,
            &base_sidebar,
            locked_count,
            total_units,
            pool_k,
        )?;

        let sidebar = order_t9_sidebar(
            base_sidebar,
            locked_count,
            &primary_candidates,
            &selected_paths,
        );

        Ok(T9Resolution {
            resolution,
            recall_candidates,
            prefix_candidates,
            path_penalties,
            sidebar,
            consumed_digits_bytes,
        })
    }
}

fn collect_t9_prefix_candidates(
    lexicon: &Lexicon,
    paths: &[T9PathChoice],
    sidebar: &[T9SidebarItem],
    locked_count: usize,
    total_units: usize,
    limit: usize,
) -> io::Result<Vec<(Candidate, usize)>> {
    let mut out = Vec::<(Candidate, usize)>::new();
    let mut seen_terms = BTreeSet::<String>::new();

    for path in paths.iter().take(2) {
        let syls = &path.syllables;
        if syls.len() <= 2 {
            continue;
        }
        let max_prefix = (syls.len() - 1).min(4);
        for k in (2..=max_prefix).rev() {
            let consumed = if k <= locked_count {
                k
            } else {
                locked_count + path.syllable_raw_ends[k - 1]
            };
            if consumed == 0 || consumed >= total_units {
                continue;
            }
            let key = syls[..k].join(" ");
            for cand in lexicon.query_dictionary_key(&key, 6)? {
                if cand.term.chars().count() == k && seen_terms.insert(cand.term.clone()) {
                    out.push((cand, consumed));
                }
            }
        }
    }

    let mut single_lists = Vec::<Vec<(Candidate, usize)>>::new();
    if locked_count > 0 {
        let mut first_syls = Vec::<String>::new();
        for p in paths {
            if let Some(first) = p.syllables.first() {
                if !first_syls.contains(first) {
                    first_syls.push(first.clone());
                }
            }
        }
        for syl in first_syls.into_iter().take(4) {
            let mut list = Vec::new();
            for cand in lexicon.query_dictionary_key(&syl, MAX_EDGE_CANDIDATES)? {
                if cand.term.chars().count() == 1 && 1 < total_units {
                    list.push((cand, 1));
                }
            }
            if !list.is_empty() {
                single_lists.push(list);
            }
        }
    } else {
        let mut reading_consumed = Vec::<(String, usize)>::new();
        for p in paths {
            if let (Some(first), Some(&raw_end)) =
                (p.syllables.first(), p.syllable_raw_ends.first())
            {
                if raw_end > 0
                    && raw_end < total_units
                    && !reading_consumed.iter().any(|(r, _)| r == first)
                {
                    reading_consumed.push((first.clone(), raw_end));
                }
            }
        }
        for item in sidebar {
            let consumed = usize::from(item.consumed_digits);
            if consumed >= 1
                && consumed < total_units
                && lexicon.pinyin.contains(&item.syllable)
                && !reading_consumed.iter().any(|(r, _)| r == &item.syllable)
            {
                reading_consumed.push((item.syllable.clone(), consumed));
            }
        }
        for (syl, consumed) in reading_consumed.into_iter().take(8) {
            let mut list = Vec::new();
            for cand in lexicon.query_dictionary_key(&syl, MAX_EDGE_CANDIDATES)? {
                if cand.term.chars().count() == 1 {
                    list.push((cand, consumed));
                }
            }
            if !list.is_empty() {
                single_lists.push(list);
            }
        }
    }

    let mut cursors = vec![0_usize; single_lists.len()];
    let mut batch = 2_usize;
    'outer: loop {
        let mut progressed = false;
        for (list, cursor) in single_lists.iter().zip(&mut cursors) {
            let end = (*cursor + batch).min(list.len());
            if *cursor < end {
                progressed = true;
                for (cand, consumed) in &list[*cursor..end] {
                    if seen_terms.insert(cand.term.clone()) {
                        out.push((cand.clone(), *consumed));
                        if out.len() >= limit {
                            break 'outer;
                        }
                    }
                }
                *cursor = end;
            }
        }
        if !progressed {
            break;
        }
        batch = 4;
    }

    out.truncate(limit);
    Ok(out)
}

fn order_t9_sidebar(
    base_sidebar: Vec<T9SidebarItem>,
    locked_count: usize,
    primary_candidates: &[Candidate],
    selected_paths: &[T9PathChoice],
) -> Vec<T9SidebarItem> {
    if base_sidebar.is_empty() {
        return base_sidebar;
    }
    let mut preferred = Vec::<String>::new();
    if let Some(winner) = primary_candidates.first() {
        if let Some(syl) = winner.pinyin.split_ascii_whitespace().nth(locked_count) {
            preferred.push(syl.to_owned());
        }
    }
    for path in selected_paths {
        if let Some(syl) = path.syllables.get(locked_count) {
            if !preferred.contains(syl) {
                preferred.push(syl.clone());
            }
        }
    }

    let mut ordered = Vec::with_capacity(base_sidebar.len());
    let mut used = vec![false; base_sidebar.len()];
    for pref in &preferred {
        if let Some(idx) = base_sidebar.iter().position(|item| item.syllable == *pref) {
            if !used[idx] {
                ordered.push(base_sidebar[idx].clone());
                used[idx] = true;
            }
        }
    }
    for (idx, item) in base_sidebar.into_iter().enumerate() {
        if !used[idx] {
            ordered.push(item);
        }
    }
    ordered
}
