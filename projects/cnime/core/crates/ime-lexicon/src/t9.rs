use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;

use ime_pinyin::{T9EdgeKind, T9Graph, T9SidebarItem, T9SidebarKind, T9Weights};

use crate::{
    Candidate, CandidateResolution, CandidateResolutionKind, CandidateScoreKind,
    IncrementalDecoder, Lexicon, LexiconLayerRole, MAX_EDGE_CANDIDATES, MAX_GUIDED_SYLLABLES,
    MAX_TOP_K, MULTI_SYLLABLE_REWARD, WORD_COST, compare_candidate, extra_segmentation_cost,
    stable_candidate_id,
};

const T9_LOCKED_BEAM_WIDTH: usize = 8;
const T9_LANE_A_BEAM_WIDTH: usize = 20;
const T9_LANE_A_PRUNED_HEAD_WIDTH: usize = 12;
const T9_LANE_C_BEAM_WIDTH: usize = 16;
const T9_HEAD_PRUNE_THRESHOLD_DIGITS: usize = 14;
const T9_HEAD_KEEP_TAIL_DIGITS: usize = 8;
const T9_DIVERSITY_SCORE_WINDOW: f32 = 2.5;
const T9_PREFIX_MIN_WEIGHT: f32 = 1_500.0;

#[derive(Clone, Debug, PartialEq)]
pub struct T9PathChoice {
    pub syllables: Vec<String>,
    pub penalty: f32,
    pub score: f32,
    pub syllable_raw_ends: Vec<usize>,
    pub is_tail_completion: bool,
    pub prior_sum: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct T9Resolution {
    pub resolution: Option<CandidateResolution>,
    pub recall_candidates: Vec<Candidate>,
    pub prefix_candidates: Vec<(Candidate, usize)>,
    pub path_penalties: BTreeMap<String, f32>,
    pub path_is_tail: BTreeMap<String, bool>,
    pub path_priors: BTreeMap<String, f32>,
    pub has_exact_paths: bool,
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
    is_tail_completion: bool,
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
        is_tail_completion: bool,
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
            is_tail_completion: prev.is_tail_completion || is_tail_completion,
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
            is_tail_completion: false,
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
                        false,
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
        let (paths, consumed, _) =
            self.select_t9_paths_inner(locked_syllables, graph, weights, max_paths)?;
        Ok((paths, consumed))
    }

    fn select_t9_paths_inner(
        &self,
        locked_syllables: &[String],
        graph: Option<&T9Graph>,
        weights: T9Weights,
        max_paths: usize,
    ) -> io::Result<(Vec<T9PathChoice>, usize, bool)> {
        if max_paths == 0 {
            return Ok((Vec::new(), 0, false));
        }
        let mut cache = PeekCache::new();
        let initial = self.expand_locked_t9_states(&mut cache, locked_syllables, weights)?;
        if initial.is_empty() {
            return Ok((Vec::new(), 0, false));
        }

        let Some(graph) = graph else {
            let min_s = initial
                .iter()
                .map(|s| s.syllables.len())
                .min()
                .unwrap_or(0);
            let mut paths = states_to_choices(initial, min_s);
            finalize_path_choices(&mut paths, max_paths);
            return Ok((paths, 0, true));
        };

        let n = graph.digit_len();
        if n == 0 {
            return Ok((Vec::new(), 0, false));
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
                        true,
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
                            false,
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
            finalize_path_choices(&mut choices_a, max_paths.min(12));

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
                    let cap_c = max_paths.min(out.len() + 4);
                    extend_unique_choices(&mut out, choices_c, cap_c);
                }
            }
            return Ok((out, graph.total_raw_bytes(), true));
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
            return Ok((out, graph.total_raw_bytes(), false));
        }

        if !lane_c_states[n].is_empty() {
            let min_c = lane_c_states[n]
                .iter()
                .map(|s| s.syllables.len())
                .min()
                .unwrap_or(1);
            let mut out = states_to_choices(std::mem::take(&mut lane_c_states[n]), min_c);
            finalize_path_choices(&mut out, max_paths);
            return Ok((out, graph.total_raw_bytes(), false));
        }

        // Prefix fallback: longest partial digit offset reached by Lane A, else Lane C.
        if let Some(best_end) = (1..n).rev().find(|&pos| !lane_a_states[pos].is_empty()) {
            let m = min_syls_a[best_end].min(lane_a_states[best_end][0].syllables.len());
            let mut out = states_to_choices(std::mem::take(&mut lane_a_states[best_end]), m);
            finalize_path_choices(&mut out, max_paths);
            return Ok((out, graph.raw_end_for_digit(best_end), true));
        }
        if let Some(best_end) = (1..n).rev().find(|&pos| !lane_c_states[pos].is_empty()) {
            let m = lane_c_states[best_end]
                .iter()
                .map(|s| s.syllables.len())
                .min()
                .unwrap_or(1);
            let mut out = states_to_choices(std::mem::take(&mut lane_c_states[best_end]), m);
            finalize_path_choices(&mut out, max_paths);
            return Ok((out, graph.raw_end_for_digit(best_end), false));
        }
        Ok((Vec::new(), 0, false))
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
                is_tail_completion: s.is_tail_completion,
                prior_sum: s.prior_sum,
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
    let best_score = deduped[0].score;
    let primary_keep = max_paths.saturating_sub(2);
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
        if used_indices.contains(&idx) || (best_score - p.score) > T9_DIVERSITY_SCORE_WINDOW {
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

        let (selected_paths, consumed_digits_bytes, has_lane_a_exact) =
            lexicon.select_t9_paths_inner(locked_syllables, graph.as_ref(), weights, 14)?;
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
                path_is_tail: BTreeMap::new(),
                path_priors: BTreeMap::new(),
                has_exact_paths: false,
                sidebar: base_sidebar,
                consumed_digits_bytes: 0,
            });
        }

        let mut path_penalties = BTreeMap::<String, f32>::new();
        let mut path_is_tail = BTreeMap::<String, bool>::new();
        let mut path_priors = BTreeMap::<String, f32>::new();
        let mut exact_raw_paths = Vec::<Vec<String>>::new();
        let mut tail_raw_paths = Vec::<Vec<String>>::new();
        let mut min_zero_pen_syls = None::<usize>;
        let mut min_exact_any_syls = usize::MAX;
        let mut min_any_syls = usize::MAX;
        for choice in &selected_paths {
            let key = choice.syllables.join(" ");
            path_penalties
                .entry(key.clone())
                .and_modify(|p| *p = p.min(choice.penalty))
                .or_insert(choice.penalty);
            // If a reading appears both as an exact path and a tail path, exact takes precedence.
            path_is_tail
                .entry(key.clone())
                .and_modify(|t| *t &= choice.is_tail_completion)
                .or_insert(choice.is_tail_completion);
            path_priors
                .entry(key)
                .and_modify(|pr| *pr = pr.max(choice.prior_sum))
                .or_insert(choice.prior_sum);
            min_any_syls = min_any_syls.min(choice.syllables.len());
            if !choice.is_tail_completion {
                min_exact_any_syls = min_exact_any_syls.min(choice.syllables.len());
                if choice.penalty <= 0.01 {
                    min_zero_pen_syls = Some(
                        min_zero_pen_syls
                            .map_or(choice.syllables.len(), |cur| cur.min(choice.syllables.len())),
                    );
                }
                exact_raw_paths.push(choice.syllables.clone());
            } else {
                tail_raw_paths.push(choice.syllables.clone());
            }
        }
        let has_exact_paths = has_lane_a_exact && !exact_raw_paths.is_empty();
        let minimum_syllables = min_zero_pen_syls
            .unwrap_or(if has_exact_paths {
                min_exact_any_syls
            } else {
                min_any_syls
            })
            .max(1);

        let pool_k = top_k.max(32).min(MAX_TOP_K);
        // Decode TailCompletion and Exact pools separately so unpenalized high-frequency
        // tail completions never evict exact Lane-A paths during retain_diverse_decode_results.
        // Run tail first and exact last so exact frontiers stay warm in the incremental cache.
        let tail_k = pool_k.min(12);
        let tail_direct = if tail_raw_paths.is_empty() {
            Vec::new()
        } else {
            lexicon.query_paths(&tail_raw_paths, tail_k)?
        };
        let tail_decoded = if tail_raw_paths.is_empty() {
            Vec::new()
        } else {
            let tail_min_syls = tail_raw_paths
                .iter()
                .map(Vec::len)
                .min()
                .unwrap_or(minimum_syllables)
                .max(1);
            self.decode_paths_scored_with_min_syllables(
                lexicon,
                &tail_raw_paths,
                tail_k,
                beam_width,
                true,
                false,
                tail_min_syls,
            )?
        };
        let exact_direct = if exact_raw_paths.is_empty() {
            Vec::new()
        } else {
            lexicon.query_paths(&exact_raw_paths, pool_k)?
        };
        let exact_decoded = if exact_raw_paths.is_empty() {
            Vec::new()
        } else {
            self.decode_paths_scored_with_min_syllables(
                lexicon,
                &exact_raw_paths,
                pool_k,
                beam_width,
                true,
                false,
                minimum_syllables,
            )?
        };

        let mut combined = BTreeMap::<(String, String), (Candidate, f32, bool)>::new();
        let mut insert_cand = |mut cand: Candidate, is_exact: bool| {
            let penalty = path_penalties.get(&cand.pinyin).copied().unwrap_or(0.0);
            let prior = path_priors.get(&cand.pinyin).copied().unwrap_or(0.0);
            let is_tail = path_is_tail.get(&cand.pinyin).copied().unwrap_or(false);
            let mut log_score = cand.base_log_score() as f32;
            if is_exact {
                let syl_cnt = cand.pinyin.split_ascii_whitespace().count();
                log_score -= extra_segmentation_cost(syl_cnt, minimum_syllables);
            }
            cand.weight = log_score;
            cand.score_kind = CandidateScoreKind::DecoderLogScore;
            let adj_score = log_score + prior - penalty;
            let key = (cand.term.clone(), cand.pinyin.clone());
            match combined.get_mut(&key) {
                Some((cur_cand, cur_adj, cur_tail)) => {
                    *cur_tail &= is_tail;
                    let is_stranded_tail = |terms: &[String]| {
                        terms.len() >= 2
                            && terms.last().is_some_and(|t| t.chars().count() == 1)
                            && terms[..terms.len() - 1]
                                .iter()
                                .any(|t| t.chars().count() >= 2)
                    };
                    let keep_whole_repr = cur_cand.terms.len() == 1
                        && cand.terms.len() > 1
                        && ((cur_cand.pinyin.split_ascii_whitespace().count() <= 2
                            && cur_cand.source_role.is_trusted())
                            || cand.terms.iter().all(|t| t.chars().count() == 1));
                    let cur_stranded = is_stranded_tail(&cur_cand.terms);
                    let cand_stranded = is_stranded_tail(&cand.terms);
                    if keep_whole_repr {
                        // Preserve 2-syllable trusted whole-word structure (or resist pure
                        // single-char fragmentation) while keeping the stronger score; let
                        // multi-word decompositions replace low-weight >=3-syl placeholder entries.
                        cur_cand.weight = cur_cand.weight.max(cand.weight);
                        *cur_adj = (*cur_adj).max(adj_score);
                    } else if cur_stranded && !cand_stranded {
                        // Never leave a surface stuck with a stranded-tail segmentation
                        // (`["新输入", "法"]`) when a clean non-stranded segmentation
                        // (`["新", "输入法"]`) of the exact same `(term, pinyin)` exists.
                        let best_w = cur_cand.weight.max(cand.weight);
                        let best_adj = (*cur_adj).max(adj_score);
                        *cur_cand = cand;
                        cur_cand.weight = best_w;
                        *cur_adj = best_adj;
                    } else if !cur_stranded && cand_stranded {
                        cur_cand.weight = cur_cand.weight.max(cand.weight);
                        *cur_adj = (*cur_adj).max(adj_score);
                    } else if adj_score > *cur_adj {
                        *cur_cand = cand;
                        *cur_adj = adj_score;
                    }
                }
                None => {
                    combined.insert(key, (cand, adj_score, is_tail));
                }
            }
        };

        for cand in exact_direct.into_iter().chain(tail_direct) {
            insert_cand(cand, true);
        }
        for res in exact_decoded.into_iter().chain(tail_decoded) {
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
        let has_zero_pen_exact = min_zero_pen_syls.is_some();
        ranked_entries.sort_by(|a, b| {
            if has_exact_paths {
                a.2.cmp(&b.2)
            } else {
                std::cmp::Ordering::Equal
            }
            .then_with(|| {
                if has_exact_paths && has_zero_pen_exact && !a.2 && !b.2 {
                    let pa = path_penalties.get(&a.0.pinyin).copied().unwrap_or(0.0) > 0.01;
                    let pb = path_penalties.get(&b.0.pinyin).copied().unwrap_or(0.0) > 0.01;
                    pa.cmp(&pb)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| b.1.total_cmp(&a.1))
            .then_with(|| compare_candidate(&a.0, &b.0))
        });

        let mut recall_candidates = Vec::<Candidate>::with_capacity(ranked_entries.len());
        let mut primary_candidates = Vec::<Candidate>::with_capacity(pool_k);
        let mut seen_terms = BTreeSet::<String>::new();
        for (cand, _, _) in ranked_entries {
            recall_candidates.push(cand.clone());
            if primary_candidates.len() < pool_k && seen_terms.insert(cand.term.clone()) {
                primary_candidates.push(cand);
            }
        }

        let all_direct_only = !primary_candidates.is_empty()
            && primary_candidates.iter().take(4).all(|c| {
                c.terms.len() == 1 && !path_is_tail.get(&c.pinyin).copied().unwrap_or(false)
            });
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
            has_exact_paths,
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
            path_is_tail,
            path_priors,
            has_exact_paths,
            sidebar,
            consumed_digits_bytes,
        })
    }
}

fn collect_t9_prefix_candidates(
    lexicon: &Lexicon,
    paths: &[T9PathChoice],
    has_exact_paths: bool,
    sidebar: &[T9SidebarItem],
    locked_count: usize,
    total_units: usize,
    limit: usize,
) -> io::Result<Vec<(Candidate, usize)>> {
    let mut out = Vec::<(Candidate, usize)>::new();
    let mut seen_terms = BTreeSet::<String>::new();

    for path in paths
        .iter()
        .filter(|p| !has_exact_paths || !p.is_tail_completion)
        .take(4)
    {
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
                if cand.term.chars().count() == k
                    && cand.source_role.is_trusted()
                    && cand.weight >= T9_PREFIX_MIN_WEIGHT
                    && seen_terms.insert(cand.term.clone())
                {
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

    let mut full_items = Vec::new();
    let mut init_items = Vec::new();
    for item in base_sidebar {
        if item.kind == T9SidebarKind::FullSyllable {
            full_items.push(item);
        } else {
            init_items.push(item);
        }
    }

    let order_group = |group: Vec<T9SidebarItem>| -> Vec<T9SidebarItem> {
        let mut ordered = Vec::with_capacity(group.len());
        let mut used = vec![false; group.len()];
        for pref in &preferred {
            if let Some(idx) = group.iter().position(|item| item.syllable == *pref)
                && !used[idx]
            {
                ordered.push(group[idx].clone());
                used[idx] = true;
            }
        }
        for (idx, item) in group.into_iter().enumerate() {
            if !used[idx] {
                ordered.push(item);
            }
        }
        ordered
    };

    let mut ordered = order_group(full_items);
    ordered.extend(order_group(init_items));
    ordered
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SourceEntry, encode};

    #[test]
    fn t9_exact_and_tail_layers_stay_isolated_and_preserve_prior_and_trailing_separator() {
        // Synthetic structural conflict mirroring a 2+1 composed path vs 1+2 / 3-char exact path
        // competing with a high-weight 7-digit TailCompletion whole word.
        let entries = vec![
            SourceEntry { term: "谱".into(), pinyin: "pu".into(), weight: 20_000.0 },
            SourceEntry { term: "及".into(), pinyin: "ji".into(), weight: 40_000.0 },
            SourceEntry { term: "答".into(), pinyin: "da".into(), weight: 10_800_000.0 },
            SourceEntry { term: "谱及".into(), pinyin: "pu ji".into(), weight: 434_000.0 },
            SourceEntry { term: "曲".into(), pinyin: "qu".into(), weight: 7_180_000.0 },
            SourceEntry { term: "里".into(), pinyin: "li".into(), weight: 120_000.0 },
            SourceEntry { term: "发".into(), pinyin: "fa".into(), weight: 120_000.0 },
            SourceEntry { term: "里发".into(), pinyin: "li fa".into(), weight: 337_000.0 },
            SourceEntry { term: "曲里".into(), pinyin: "qu li".into(), weight: 29_000.0 },
            SourceEntry { term: "曲里发".into(), pinyin: "qu li fa".into(), weight: 801.0 },
            // Tail completion whole word (extra 7th digit '6' for `dao`).
            SourceEntry { term: "谱及到".into(), pinyin: "pu ji dao".into(), weight: 6_990.0 },
            SourceEntry { term: "到".into(), pinyin: "dao".into(), weight: 500_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let mut decoder = IncrementalDecoder::default();

        let res = decoder
            .resolve_t9(&lexicon, &[], "785432", 16, 16, T9Weights::default())
            .unwrap();
        assert!(res.has_exact_paths);
        assert_eq!(res.path_is_tail.get("qu li fa"), Some(&false));
        assert_eq!(res.path_is_tail.get("pu ji da"), Some(&false));
        assert_eq!(res.path_is_tail.get("pu ji dao"), Some(&true));
        // `qu li fa` has stronger syllable prior sum than `pu ji da`.
        assert!(
            res.path_priors["qu li fa"] > res.path_priors["pu ji da"],
            "priors={:?}",
            res.path_priors
        );

        let primary = &res.resolution.as_ref().unwrap().candidates;
        let first_tail_pos = primary
            .iter()
            .position(|c| res.path_is_tail.get(&c.pinyin).copied().unwrap_or(false));
        let last_exact_pos = primary
            .iter()
            .rposition(|c| !res.path_is_tail.get(&c.pinyin).copied().unwrap_or(false));
        if let (Some(tail_pos), Some(exact_pos)) = (first_tail_pos, last_exact_pos) {
            assert!(
                exact_pos < tail_pos,
                "exact candidates must precede tail completions: {primary:?}"
            );
        }
        assert!(
            primary
                .iter()
                .any(|c| c.pinyin == "qu li fa" && !res.path_is_tail[&c.pinyin]),
            "exact Lane-A candidate missing: {primary:?}"
        );

        // Trailing apostrophe disables TailCompletion and preserves consumed_digits_bytes == 7.
        let closed = decoder
            .resolve_t9(&lexicon, &[], "785432'", 16, 16, T9Weights::default())
            .unwrap();
        assert_eq!(closed.consumed_digits_bytes, 7);
        assert!(closed.path_is_tail.values().all(|&is_tail| !is_tail));
        assert!(
            !closed
                .recall_candidates
                .iter()
                .any(|c| c.pinyin == "pu ji dao")
        );

        // Sidebar places all FullSyllable items ahead of any DigraphInitial/SingleInitial items.
        let first_init = res
            .sidebar
            .iter()
            .position(|s| s.kind != T9SidebarKind::FullSyllable);
        let last_full = res
            .sidebar
            .iter()
            .rposition(|s| s.kind == T9SidebarKind::FullSyllable);
        if let (Some(i_pos), Some(f_pos)) = (first_init, last_full) {
            assert!(f_pos < i_pos, "sidebar={:?}", res.sidebar);
        }
    }

    #[test]
    fn t9_all_direct_only_rejects_tail_completion_whole_word() {
        // 2-syllable input where exact path has only composed terms, while a TailCompletion
        // adds a single whole-dictionary entry; resolution.kind must NOT be marked Exact.
        let entries = vec![
            SourceEntry { term: "甲".into(), pinyin: "ni".into(), weight: 500.0 },
            SourceEntry { term: "乙".into(), pinyin: "ha".into(), weight: 500.0 },
            SourceEntry { term: "甲丙".into(), pinyin: "ni hao".into(), weight: 90_000.0 },
            SourceEntry { term: "丙".into(), pinyin: "hao".into(), weight: 500.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let mut decoder = IncrementalDecoder::default();
        let res = decoder
            .resolve_t9(&lexicon, &[], "6442", 8, 16, T9Weights::default())
            .unwrap();
        assert_eq!(res.path_is_tail.get("ni hao"), Some(&true));
        let resolution = res.resolution.expect("resolution present");
        assert_eq!(
            resolution.kind,
            CandidateResolutionKind::Decoded,
            "tail-completion whole word must not trigger Exact: {resolution:?}"
        );
    }

    #[test]
    fn t9_all_direct_only_negative_when_only_tail_whole_word_exists() {
        // When there are NO exact FullSyllable paths (only a TailCompletion path `ma nong` for `62666`),
        // `has_exact_paths` must be false and `resolution.kind` must NOT be Exact.
        let entries = vec![
            SourceEntry { term: "马".into(), pinyin: "ma".into(), weight: 1_000.0 },
            SourceEntry { term: "农".into(), pinyin: "nong".into(), weight: 1_000.0 },
            SourceEntry { term: "码农".into(), pinyin: "ma nong".into(), weight: 50_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let mut decoder = IncrementalDecoder::default();
        let res = decoder
            .resolve_t9(&lexicon, &[], "62666", 8, 16, T9Weights::default())
            .unwrap();
        assert!(!res.has_exact_paths);
        assert_eq!(res.path_is_tail.get("ma nong"), Some(&true));
        let resolution = res.resolution.expect("resolution present");
        assert_eq!(resolution.kind, CandidateResolutionKind::Decoded);
        assert_eq!(resolution.candidates[0].term, "码农");
    }

    #[test]
    fn t9_score_bounded_diversity_and_zombie_placeholder_decomposition_and_prefix_hygiene() {
        // 1. Score-bounded diversity in `finalize_path_choices`: a close-score 6th reading sharing
        //    the first syllable (`xi huan shen se diao`) must NOT be evicted by distant-score paths.
        let mut choices = vec![
            T9PathChoice { syllables: vec!["yi".into(), "huan".into(), "shen".into(), "re".into(), "dian".into()], penalty: 0.0, score: 14.3, syllable_raw_ends: vec![2,6,10,12,16], is_tail_completion: false, prior_sum: -7.9 },
            T9PathChoice { syllables: vec!["xi".into(), "guan".into(), "shen".into(), "re".into(), "dian".into()], penalty: 0.0, score: 14.2, syllable_raw_ends: vec![2,6,10,12,16], is_tail_completion: false, prior_sum: -8.3 },
            T9PathChoice { syllables: vec!["xi".into(), "huan".into(), "shen".into(), "re".into(), "dian".into()], penalty: 0.0, score: 14.1, syllable_raw_ends: vec![2,6,10,12,16], is_tail_completion: false, prior_sum: -8.5 },
            T9PathChoice { syllables: vec!["xi".into(), "guan".into(), "shen".into(), "se".into(), "diao".into()], penalty: 0.0, score: 13.8, syllable_raw_ends: vec![2,6,10,12,16], is_tail_completion: false, prior_sum: -9.0 },
            T9PathChoice { syllables: vec!["yi".into(), "guan".into(), "shen".into(), "re".into(), "dian".into()], penalty: 0.0, score: 13.7, syllable_raw_ends: vec![2,6,10,12,16], is_tail_completion: false, prior_sum: -7.8 },
            T9PathChoice { syllables: vec!["xi".into(), "huan".into(), "shen".into(), "se".into(), "diao".into()], penalty: 0.0, score: 13.65, syllable_raw_ends: vec![2,6,10,12,16], is_tail_completion: false, prior_sum: -9.2 },
            T9PathChoice { syllables: vec!["zi".into(), "huan".into(), "shen".into(), "re".into(), "dian".into()], penalty: 0.0, score: 10.5, syllable_raw_ends: vec![2,6,10,12,16], is_tail_completion: false, prior_sum: -8.5 },
            T9PathChoice { syllables: vec!["zhi".into(), "tan".into(), "shen".into(), "re".into(), "dian".into()], penalty: 0.0, score: 9.8, syllable_raw_ends: vec![3,6,10,12,16], is_tail_completion: false, prior_sum: -8.5 },
        ];
        finalize_path_choices(&mut choices, 7);
        assert!(
            choices.iter().any(|p| p.syllables == ["xi", "huan", "shen", "se", "diao"]),
            "close-score 6th reading was evicted by distant diversity paths: {choices:?}"
        );

        // 2. Zombie w=100 4-syl whole entry (`新输入法`) yields its `terms` representation to the
        //    stronger `1+3` composed path (`["新", "输入法"]`), AND low-weight / RecallOnly
        //    multi-char prefixes (`因输`) are excluded from `prefix_candidates`.
        let layered = vec![
            crate::LayeredSourceEntry { entry: SourceEntry { term: "新".into(), pinyin: "xin".into(), weight: 2_200_000.0 }, role: LexiconLayerRole::Trusted },
            crate::LayeredSourceEntry { entry: SourceEntry { term: "音".into(), pinyin: "yin".into(), weight: 1_100_000.0 }, role: LexiconLayerRole::Trusted },
            crate::LayeredSourceEntry { entry: SourceEntry { term: "输".into(), pinyin: "shu".into(), weight: 500_000.0 }, role: LexiconLayerRole::Trusted },
            crate::LayeredSourceEntry { entry: SourceEntry { term: "入".into(), pinyin: "ru".into(), weight: 500_000.0 }, role: LexiconLayerRole::Trusted },
            crate::LayeredSourceEntry { entry: SourceEntry { term: "法".into(), pinyin: "fa".into(), weight: 2_500_000.0 }, role: LexiconLayerRole::Trusted },
            crate::LayeredSourceEntry { entry: SourceEntry { term: "输入法".into(), pinyin: "shu ru fa".into(), weight: 120_000.0 }, role: LexiconLayerRole::Trusted },
            crate::LayeredSourceEntry { entry: SourceEntry { term: "新输入法".into(), pinyin: "xin shu ru fa".into(), weight: 100.0 }, role: LexiconLayerRole::Trusted },
            crate::LayeredSourceEntry { entry: SourceEntry { term: "新书".into(), pinyin: "xin shu".into(), weight: 66_000.0 }, role: LexiconLayerRole::Trusted },
            crate::LayeredSourceEntry { entry: SourceEntry { term: "因输".into(), pinyin: "yin shu".into(), weight: 220.0 }, role: LexiconLayerRole::RecallOnly },
        ];
        let lexicon = Lexicon::from_bytes(crate::encode_layered_v5(&layered).unwrap()).unwrap();
        let mut decoder = IncrementalDecoder::default();
        let res = decoder
            .resolve_t9(&lexicon, &[], "9467487832", 16, 16, T9Weights::default())
            .unwrap();
        let primary = &res.resolution.as_ref().unwrap().candidates;
        let top_new = primary.iter().find(|c| c.term == "新输入法").expect("新输入法 present");
        assert_eq!(
            top_new.terms,
            vec!["新".to_owned(), "输入法".to_owned()],
            "zombie 100.0 placeholder must not override stronger 1+3 decomposition: {top_new:?}"
        );
        assert!(
            !res.prefix_candidates.iter().any(|(c, _)| c.term == "因输"),
            "RecallOnly low-weight prefix leaked into T9 prefixes: {:?}",
            res.prefix_candidates
        );
        assert!(
            res.prefix_candidates.iter().any(|(c, _)| c.term == "新书"),
            "Trusted high-weight prefix missing: {:?}",
            res.prefix_candidates
        );
    }
}
