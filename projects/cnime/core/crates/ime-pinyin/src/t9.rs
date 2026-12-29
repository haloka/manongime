use std::collections::BTreeSet;

use crate::{MAX_INPUT_BYTES, PinyinError, PinyinErrorKind};

const NUM_T9_KEYS: usize = 8;
const EMPTY_CHILD: u16 = u16::MAX;
const MAX_FULL_AT_NODE: usize = 24;
const MAX_TAIL_AT_NODE: usize = 5;
const MAX_TAIL_ADDED_DIGITS: u8 = 4;
const MAX_SINGLE_INIT_SYLLABLES: usize = 9;
const MAX_DIGRAPH_INIT_SYLLABLES: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct T9Weights {
    pub w_full: f32,
    pub w_bi_init: f32,
    pub w_single_init: f32,
    pub w_tail_prefix: f32,
    pub w_prior_scale: f32,
}

impl Default for T9Weights {
    fn default() -> Self {
        Self {
            w_full: 0.0,
            w_bi_init: 1.4,
            w_single_init: 2.0,
            w_tail_prefix: 2.0,
            w_prior_scale: 0.8,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum T9SidebarKind {
    FullSyllable,
    DigraphInitial,
    SingleInitial,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct T9SidebarItem {
    pub syllable: String,
    pub consumed_digits: u8,
    pub kind: T9SidebarKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum T9EdgeKind {
    FullSyllable,
    DigraphInitial,
    SingleInitial,
    TailCompletion { added_digits: u8 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct T9Edge {
    pub start_digit: usize,
    pub end_digit: usize,
    pub start_raw_byte: usize,
    pub end_raw_byte: usize,
    pub syllable: String,
    pub matched_token: String,
    pub kind: T9EdgeKind,
    pub penalty: f32,
    pub prior: f32,
}

/// Pure `'2'..'9'` digit-interval constraint pinning `[start_digit, end_digit)` to `syllable`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct T9SlotConstraint {
    pub start_digit: usize,
    pub end_digit: usize,
    pub syllable: String,
}

#[inline]
#[must_use]
pub fn t9_edge_allowed(edge: &T9Edge, constraints: &[T9SlotConstraint]) -> bool {
    constraints.iter().all(|c| {
        edge.end_digit <= c.start_digit
            || edge.start_digit >= c.end_digit
            || (edge.start_digit == c.start_digit
                && edge.end_digit == c.end_digit
                && edge.syllable == c.syllable)
    })
}

#[derive(Clone, Debug)]
pub struct T9Graph {
    digits: String,
    raw_end_for_digits: Vec<usize>,
    forced_boundaries: Vec<usize>,
    total_raw_bytes: usize,
    ends_with_separator: bool,
    edges_from: Vec<Vec<T9Edge>>,
}

impl T9Graph {
    #[must_use]
    pub fn digit_len(&self) -> usize {
        self.digits.len()
    }

    #[must_use]
    pub fn digits(&self) -> &str {
        &self.digits
    }

    #[must_use]
    pub fn total_raw_bytes(&self) -> usize {
        self.total_raw_bytes
    }

    #[must_use]
    pub fn ends_with_separator(&self) -> bool {
        self.ends_with_separator
    }

    #[must_use]
    pub fn raw_end_for_digit(&self, digit_offset: usize) -> usize {
        self.raw_end_for_digits
            .get(digit_offset)
            .copied()
            .unwrap_or(self.total_raw_bytes)
    }

    #[must_use]
    pub fn edges_at(&self, digit_offset: usize) -> &[T9Edge] {
        self.edges_from
            .get(digit_offset)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    #[must_use]
    pub fn forced_boundaries(&self) -> &[usize] {
        &self.forced_boundaries
    }
}

#[derive(Clone, Copy, Debug)]
struct T9Node {
    children: [u16; NUM_T9_KEYS],
    full_start: u32,
    init_start: u32,
    tail_start: u32,
    full_len: u8,
    init_len: u8,
    tail_len: u8,
}

impl Default for T9Node {
    fn default() -> Self {
        Self {
            children: [EMPTY_CHILD; NUM_T9_KEYS],
            full_start: 0,
            init_start: 0,
            tail_start: 0,
            full_len: 0,
            init_len: 0,
            tail_len: 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct T9InitRef {
    syllable_id: u16,
    token: [u8; 2],
    token_len: u8,
}

#[derive(Clone, Copy, Debug)]
struct T9TailRef {
    syllable_id: u16,
    added_digits: u8,
}

/// Compact 8-ary T9 syllable trie (< 16 KB resident heap for the ~434-syllable Mandarin table).
#[derive(Clone, Debug, PartialEq)]
pub struct T9Trie {
    nodes: Vec<T9Node>,
    syl_bytes: Vec<u8>,
    syl_offsets: Vec<u32>,
    syl_priors: Vec<f32>,
    full_pool: Vec<u16>,
    init_pool: Vec<T9InitRef>,
    tail_pool: Vec<T9TailRef>,
}

// `PartialEq` helper structs only don't need PartialEq outside test assertions; implement PartialEq
// cleanly so PinyinTable keeps `#[derive(PartialEq)]`.
impl PartialEq for T9Node {
    fn eq(&self, other: &Self) -> bool {
        self.children == other.children
            && self.full_start == other.full_start
            && self.init_start == other.init_start
            && self.tail_start == other.tail_start
            && self.full_len == other.full_len
            && self.init_len == other.init_len
            && self.tail_len == other.tail_len
    }
}

impl PartialEq for T9InitRef {
    fn eq(&self, other: &Self) -> bool {
        self.syllable_id == other.syllable_id
            && self.token == other.token
            && self.token_len == other.token_len
    }
}

impl PartialEq for T9TailRef {
    fn eq(&self, other: &Self) -> bool {
        self.syllable_id == other.syllable_id && self.added_digits == other.added_digits
    }
}

#[must_use]
pub const fn letter_to_t9_digit(ch: char) -> Option<u8> {
    match ch.to_ascii_lowercase() {
        'a' | 'b' | 'c' => Some(b'2'),
        'd' | 'e' | 'f' => Some(b'3'),
        'g' | 'h' | 'i' => Some(b'4'),
        'j' | 'k' | 'l' => Some(b'5'),
        'm' | 'n' | 'o' => Some(b'6'),
        'p' | 'q' | 'r' | 's' => Some(b'7'),
        't' | 'u' | 'v' => Some(b'8'),
        'w' | 'x' | 'y' | 'z' => Some(b'9'),
        _ => None,
    }
}

/// Converts a pinyin string into T9 digits, preserving syllable separators as `'`.
pub fn pinyin_to_t9_digits(input: &str) -> Result<String, PinyinError> {
    convert_pinyin_to_t9(input, true)
}

/// Converts a pinyin string into continuous T9 digits `'2'..'9'` without separators.
pub fn pinyin_to_t9_continuous(input: &str) -> Result<String, PinyinError> {
    convert_pinyin_to_t9(input, false)
}

fn convert_pinyin_to_t9(input: &str, keep_separators: bool) -> Result<String, PinyinError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(PinyinError::new(
            PinyinErrorKind::Empty,
            "pinyin must not be empty",
        ));
    }
    if trimmed.len() > MAX_INPUT_BYTES * 2 {
        return Err(PinyinError::new(
            PinyinErrorKind::InputTooLong,
            "pinyin input too long for T9 conversion",
        ));
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut last_sep = true;
    for ch in trimmed.chars() {
        if let Some(digit) = letter_to_t9_digit(ch) {
            out.push(char::from(digit));
            last_sep = false;
        } else if matches!(ch, ' ' | '\'' | '-') {
            if keep_separators && !last_sep {
                out.push('\'');
                last_sep = true;
            }
        } else {
            return Err(PinyinError::new(
                PinyinErrorKind::InvalidCharacter,
                format!("invalid pinyin character for T9: {ch}"),
            ));
        }
    }
    while out.ends_with('\'') {
        out.pop();
    }
    if out.is_empty() {
        return Err(PinyinError::new(
            PinyinErrorKind::Empty,
            "pinyin contains no letters",
        ));
    }
    Ok(out)
}

#[inline]
const fn digit_to_slot(digit: u8) -> Option<usize> {
    if digit >= b'2' && digit <= b'9' {
        Some((digit - b'2') as usize)
    } else {
        None
    }
}

fn initials_for_digit(digit: u8) -> &'static [u8] {
    match digit {
        b'2' => b"abc",
        b'3' => b"def",
        b'4' => b"gh",
        b'5' => b"jkl",
        b'6' => b"mno",
        b'7' => b"pqrs",
        b'8' => b"t",
        b'9' => b"wxzy",
        _ => b"",
    }
}

impl T9Trie {
    #[must_use]
    pub fn build(syllables: &[String]) -> Self {
        let mut syl_bytes = Vec::with_capacity(syllables.len() * 4);
        let mut syl_offsets = Vec::with_capacity(syllables.len() + 1);
        let mut syl_priors = Vec::with_capacity(syllables.len());
        let mut syl_digit_keys = Vec::with_capacity(syllables.len());

        for syl in syllables {
            syl_offsets.push(u32::try_from(syl_bytes.len()).unwrap_or(u32::MAX));
            syl_bytes.extend_from_slice(syl.as_bytes());
            syl_priors.push(mandarin_syllable_prior(syl));
            let digits: Vec<u8> = syl.chars().filter_map(letter_to_t9_digit).collect();
            syl_digit_keys.push(digits);
        }
        syl_offsets.push(u32::try_from(syl_bytes.len()).unwrap_or(u32::MAX));

        let mut nodes = vec![T9Node::default()];
        let mut exact_at_node: Vec<Vec<u16>> = vec![Vec::new()];

        for (idx, digits) in syl_digit_keys.iter().enumerate() {
            if digits.is_empty() || digits.len() != syllables[idx].len() {
                continue;
            }
            let mut cur = 0_usize;
            for &d in digits {
                let Some(slot) = digit_to_slot(d) else {
                    cur = usize::MAX;
                    break;
                };
                let next = if nodes[cur].children[slot] == EMPTY_CHILD {
                    let id = nodes.len();
                    if id >= usize::from(EMPTY_CHILD) {
                        cur = usize::MAX;
                        break;
                    }
                    nodes.push(T9Node::default());
                    exact_at_node.push(Vec::new());
                    nodes[cur].children[slot] = id as u16;
                    id
                } else {
                    nodes[cur].children[slot] as usize
                };
                cur = next;
            }
            if cur < nodes.len() {
                exact_at_node[cur].push(idx as u16);
            }
        }

        let cmp_syl_desc = |&a: &u16, &b: &u16| {
            syl_priors[usize::from(b)]
                .total_cmp(&syl_priors[usize::from(a)])
                .then_with(|| syllables[usize::from(b)].len().cmp(&syllables[usize::from(a)].len()))
                .then_with(|| syllables[usize::from(a)].cmp(&syllables[usize::from(b)]))
        };

        let mut full_pool = Vec::<u16>::new();
        for node_idx in 0..nodes.len() {
            let mut list = std::mem::take(&mut exact_at_node[node_idx]);
            list.sort_by(cmp_syl_desc);
            list.truncate(MAX_FULL_AT_NODE);
            let start = u32::try_from(full_pool.len()).unwrap_or(u32::MAX);
            let len = u8::try_from(list.len()).unwrap_or(u8::MAX);
            full_pool.extend_from_slice(&list);
            nodes[node_idx].full_start = start;
            nodes[node_idx].full_len = len;
        }

        // Depth-1 SingleInitial edges & Depth-2 DigraphInitial (zh/ch/sh) edges.
        let mut init_pool = Vec::<T9InitRef>::new();
        for slot in 0..NUM_T9_KEYS {
            let child_idx = nodes[0].children[slot];
            if child_idx == EMPTY_CHILD {
                continue;
            }
            let digit = b'2' + (slot as u8);
            let node_idx = usize::from(child_idx);
            let start_usize = init_pool.len();
            let start = u32::try_from(start_usize).unwrap_or(u32::MAX);
            for &ch in initials_for_digit(digit) {
                let mut matches: Vec<u16> = syllables
                    .iter()
                    .enumerate()
                    .filter_map(|(i, s)| {
                        (s.as_bytes().first() == Some(&ch) && s.len() >= 2).then_some(i as u16)
                    })
                    .collect();
                matches.sort_by(cmp_syl_desc);
                matches.truncate(MAX_SINGLE_INIT_SYLLABLES);
                for sid in matches {
                    init_pool.push(T9InitRef {
                        syllable_id: sid,
                        token: [ch, 0],
                        token_len: 1,
                    });
                }
            }
            let len = init_pool.len().saturating_sub(start_usize);
            nodes[node_idx].init_start = start;
            nodes[node_idx].init_len = u8::try_from(len).unwrap_or(u8::MAX);
        }

        for &(digits, dg) in &[("94", b"zh"), ("24", b"ch"), ("74", b"sh")] {
            if let Some(node_idx) = lookup_node_id(&nodes, digits.as_bytes()) {
                let dg_str = std::str::from_utf8(dg).unwrap_or("");
                let mut matches: Vec<u16> = syllables
                    .iter()
                    .enumerate()
                    .filter_map(|(i, s)| {
                        (s.starts_with(dg_str) && s.len() > 2).then_some(i as u16)
                    })
                    .collect();
                matches.sort_by(cmp_syl_desc);
                matches.truncate(MAX_DIGRAPH_INIT_SYLLABLES);
                let start_usize = init_pool.len();
                let start = u32::try_from(start_usize).unwrap_or(u32::MAX);
                for sid in matches {
                    init_pool.push(T9InitRef {
                        syllable_id: sid,
                        token: *dg,
                        token_len: 2,
                    });
                }
                let len = init_pool.len().saturating_sub(start_usize);
                nodes[node_idx].init_start = start;
                nodes[node_idx].init_len = u8::try_from(len).unwrap_or(u8::MAX);
            }
        }

        // Subtree TailCompletion edges (strictly deeper nodes within MAX_TAIL_ADDED_DIGITS).
        let mut tail_pool = Vec::<T9TailRef>::new();
        for node_idx in 1..nodes.len() {
            let mut deeper = Vec::<(u16, u8, f32)>::new();
            collect_subtree_syllables(
                &nodes,
                &full_pool,
                &syl_priors,
                node_idx,
                0,
                &mut deeper,
            );
            deeper.sort_by(|a, b| {
                b.2.total_cmp(&a.2)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.0.cmp(&b.0))
            });
            deeper.dedup_by_key(|item| item.0);
            deeper.truncate(MAX_TAIL_AT_NODE);
            let start_usize = tail_pool.len();
            let start = u32::try_from(start_usize).unwrap_or(u32::MAX);
            for (sid, added, _) in &deeper {
                tail_pool.push(T9TailRef {
                    syllable_id: *sid,
                    added_digits: *added,
                });
            }
            let len = tail_pool.len().saturating_sub(start_usize);
            nodes[node_idx].tail_start = start;
            nodes[node_idx].tail_len = u8::try_from(len).unwrap_or(u8::MAX);
        }

        Self {
            nodes,
            syl_bytes,
            syl_offsets,
            syl_priors,
            full_pool,
            init_pool,
            tail_pool,
        }
    }

    #[must_use]
    pub fn heap_bytes(&self) -> usize {
        self.nodes.len() * std::mem::size_of::<T9Node>()
            + self.syl_bytes.len()
            + self.syl_offsets.len() * std::mem::size_of::<u32>()
            + self.syl_priors.len() * std::mem::size_of::<f32>()
            + self.full_pool.len() * std::mem::size_of::<u16>()
            + self.init_pool.len() * std::mem::size_of::<T9InitRef>()
            + self.tail_pool.len() * std::mem::size_of::<T9TailRef>()
    }

    #[must_use]
    pub fn syllable(&self, id: u16) -> &str {
        let idx = usize::from(id);
        let start = *self.syl_offsets.get(idx).unwrap_or(&0) as usize;
        let end = *self.syl_offsets.get(idx + 1).unwrap_or(&0) as usize;
        if start <= end && end <= self.syl_bytes.len() {
            std::str::from_utf8(&self.syl_bytes[start..end]).unwrap_or("")
        } else {
            ""
        }
    }

    #[must_use]
    pub fn syllable_prior(&self, id: u16) -> f32 {
        self.syl_priors
            .get(usize::from(id))
            .copied()
            .unwrap_or(-7.5)
    }

    #[must_use]
    pub fn prior_for_syllable(&self, syl: &str) -> f32 {
        mandarin_syllable_prior(syl)
    }

    pub fn build_graph(&self, raw_digits: &str, weights: T9Weights) -> Result<T9Graph, PinyinError> {
        self.build_graph_constrained(raw_digits, weights, &[])
    }

    pub fn build_graph_constrained(
        &self,
        raw_digits: &str,
        weights: T9Weights,
        constraints: &[T9SlotConstraint],
    ) -> Result<T9Graph, PinyinError> {
        let parsed = parse_t9_input(raw_digits)?;
        let n = parsed.digits.len();
        let valid_constraints: Vec<T9SlotConstraint> = constraints
            .iter()
            .filter_map(|c| {
                let clean = c.syllable.trim().to_ascii_lowercase();
                if c.start_digit < c.end_digit
                    && c.end_digit <= n
                    && !clean.is_empty()
                    && clean.bytes().all(|b| b.is_ascii_lowercase())
                {
                    Some(T9SlotConstraint {
                        start_digit: c.start_digit,
                        end_digit: c.end_digit,
                        syllable: clean,
                    })
                } else {
                    None
                }
            })
            .collect();
        let bytes = parsed.digits.as_bytes();
        let mut edges_from = vec![Vec::<T9Edge>::new(); n];

        for start in 0..n {
            let start_raw_byte = parsed.raw_end_for_digits[start];
            let mut node = 0_usize;
            for offset in start..n {
                // Forced separator strictly blocks an edge that crosses it.
                if offset > start && parsed.forced_boundaries.contains(&offset) {
                    break;
                }
                let Some(slot) = digit_to_slot(bytes[offset]) else {
                    break;
                };
                let child = self.nodes[node].children[slot];
                if child == EMPTY_CHILD {
                    break;
                }
                node = usize::from(child);
                let end = offset + 1;
                let end_raw_byte = parsed.raw_end_for_digits[end];

                // Exact full-syllable edges matching node `digits[start..end]`.
                let f_start = self.nodes[node].full_start as usize;
                let f_end = f_start + usize::from(self.nodes[node].full_len);
                for &sid in &self.full_pool[f_start..f_end] {
                    let syl = self.syllable(sid).to_owned();
                    let edge = T9Edge {
                        start_digit: start,
                        end_digit: end,
                        start_raw_byte,
                        end_raw_byte,
                        matched_token: syl.clone(),
                        syllable: syl,
                        kind: T9EdgeKind::FullSyllable,
                        penalty: weights.w_full,
                        prior: self.syllable_prior(sid),
                    };
                    if valid_constraints.is_empty() || t9_edge_allowed(&edge, &valid_constraints) {
                        edges_from[start].push(edge);
                    }
                }

                // Digraph or single-letter initial edges (expanded to valid table syllables).
                let i_start = self.nodes[node].init_start as usize;
                let i_end = i_start + usize::from(self.nodes[node].init_len);
                for init_ref in &self.init_pool[i_start..i_end] {
                    let token =
                        std::str::from_utf8(&init_ref.token[..usize::from(init_ref.token_len)])
                            .unwrap_or("")
                            .to_owned();
                    let kind = if init_ref.token_len == 2 {
                        T9EdgeKind::DigraphInitial
                    } else {
                        T9EdgeKind::SingleInitial
                    };
                    let penalty = match kind {
                        T9EdgeKind::DigraphInitial => weights.w_bi_init,
                        T9EdgeKind::SingleInitial => weights.w_single_init,
                        _ => weights.w_single_init,
                    };
                    let edge = T9Edge {
                        start_digit: start,
                        end_digit: end,
                        start_raw_byte,
                        end_raw_byte,
                        syllable: self.syllable(init_ref.syllable_id).to_owned(),
                        matched_token: token,
                        kind,
                        penalty,
                        prior: self.syllable_prior(init_ref.syllable_id),
                    };
                    if valid_constraints.is_empty() || t9_edge_allowed(&edge, &valid_constraints) {
                        edges_from[start].push(edge);
                    }
                }

                // Active unfinished tail completion at the final digit offset when not closed by `'`.
                if end == n && !parsed.ends_with_separator {
                    let t_start = self.nodes[node].tail_start as usize;
                    let t_end = t_start + usize::from(self.nodes[node].tail_len);
                    for tail_ref in &self.tail_pool[t_start..t_end] {
                        let syl = self.syllable(tail_ref.syllable_id).to_owned();
                        let edge = T9Edge {
                            start_digit: start,
                            end_digit: end,
                            start_raw_byte,
                            end_raw_byte,
                            matched_token: syl.clone(),
                            syllable: syl,
                            kind: T9EdgeKind::TailCompletion {
                                added_digits: tail_ref.added_digits,
                            },
                            penalty: weights.w_tail_prefix * f32::from(tail_ref.added_digits),
                            prior: self.syllable_prior(tail_ref.syllable_id),
                        };
                        if valid_constraints.is_empty()
                            || t9_edge_allowed(&edge, &valid_constraints)
                        {
                            edges_from[start].push(edge);
                        }
                    }
                }
            }
        }

        Ok(T9Graph {
            digits: parsed.digits,
            raw_end_for_digits: parsed.raw_end_for_digits,
            forced_boundaries: parsed.forced_boundaries,
            total_raw_bytes: parsed.total_raw_bytes,
            ends_with_separator: parsed.ends_with_separator,
            edges_from,
        })
    }

    /// Lists distinct leading syllable/initial options at digit offset 0 for the T9 left sidebar.
    #[must_use]
    pub fn sidebar_candidates(&self, graph: &T9Graph) -> Vec<T9SidebarItem> {
        let edges = graph.edges_at(0);
        if edges.is_empty() {
            return Vec::new();
        }
        let n = graph.digit_len();
        let mut reachable = vec![false; n + 1];
        reachable[n] = true;
        for pos in (0..n).rev() {
            if graph.edges_at(pos).iter().any(|edge| {
                matches!(
                    edge.kind,
                    T9EdgeKind::FullSyllable | T9EdgeKind::TailCompletion { .. }
                ) && reachable[edge.end_digit]
            }) {
                reachable[pos] = true;
            }
        }

        let mut full_rows: Vec<(bool, usize, f32, String, u8)> = Vec::new();
        let mut init_rows: Vec<(usize, f32, String, u8, T9SidebarKind)> = Vec::new();
        let mut seen = BTreeSet::<String>::new();

        for edge in edges {
            let consumed = u8::try_from(edge.end_raw_byte).unwrap_or(u8::MAX);
            match edge.kind {
                T9EdgeKind::FullSyllable => {
                    if seen.insert(edge.syllable.clone()) {
                        let reach = reachable[edge.end_digit];
                        let len = edge.syllable.len();
                        // Single-vowel syllables (`a`, `e`, `o`) are rare standalone locks when
                        // multi-letter syllables also match at position 0.
                        let adj_len = if len == 1 { 0 } else { len };
                        full_rows.push((reach, adj_len, edge.prior, edge.syllable.clone(), consumed));
                    }
                }
                T9EdgeKind::DigraphInitial | T9EdgeKind::SingleInitial => {
                    if seen.insert(edge.matched_token.clone()) {
                        let reach_bonus = if reachable[edge.end_digit] { 2.0 } else { 0.0 };
                        let kind = if edge.kind == T9EdgeKind::DigraphInitial {
                            T9SidebarKind::DigraphInitial
                        } else {
                            T9SidebarKind::SingleInitial
                        };
                        init_rows.push((
                            edge.matched_token.len(),
                            edge.prior + reach_bonus,
                            edge.matched_token.clone(),
                            consumed,
                            kind,
                        ));
                    }
                }
                T9EdgeKind::TailCompletion { .. } => {}
            }
        }

        full_rows.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| b.2.total_cmp(&a.2))
                .then_with(|| a.3.cmp(&b.3))
        });
        init_rows.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.total_cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        let mut out = Vec::with_capacity(full_rows.len() + init_rows.len());
        for (_, _, _, syllable, consumed_digits) in full_rows {
            out.push(T9SidebarItem {
                syllable,
                consumed_digits,
                kind: T9SidebarKind::FullSyllable,
            });
        }
        for (_, _, syllable, consumed_digits, kind) in init_rows {
            out.push(T9SidebarItem {
                syllable,
                consumed_digits,
                kind,
            });
        }
        out
    }
}

fn lookup_node_id(nodes: &[T9Node], digits: &[u8]) -> Option<usize> {
    let mut cur = 0_usize;
    for &d in digits {
        let slot = digit_to_slot(d)?;
        let next = nodes[cur].children[slot];
        if next == EMPTY_CHILD {
            return None;
        }
        cur = usize::from(next);
    }
    Some(cur)
}

fn collect_subtree_syllables(
    nodes: &[T9Node],
    full_pool: &[u16],
    syl_priors: &[f32],
    node_idx: usize,
    depth: u8,
    out: &mut Vec<(u16, u8, f32)>,
) {
    if depth >= 1 && depth <= MAX_TAIL_ADDED_DIGITS {
        let start = nodes[node_idx].full_start as usize;
        let end = start + usize::from(nodes[node_idx].full_len);
        for &sid in &full_pool[start..end] {
            let score = syl_priors[usize::from(sid)] - 0.35 * f32::from(depth);
            out.push((sid, depth, score));
        }
    }
    if depth == MAX_TAIL_ADDED_DIGITS {
        return;
    }
    for &child in &nodes[node_idx].children {
        if child != EMPTY_CHILD {
            collect_subtree_syllables(
                nodes,
                full_pool,
                syl_priors,
                usize::from(child),
                depth + 1,
                out,
            );
        }
    }
}

struct ParsedT9Input {
    digits: String,
    forced_boundaries: Vec<usize>,
    raw_end_for_digits: Vec<usize>,
    total_raw_bytes: usize,
    ends_with_separator: bool,
}

fn parse_t9_input(input: &str) -> Result<ParsedT9Input, PinyinError> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(PinyinError::new(
            PinyinErrorKind::InputTooLong,
            format!(
                "T9 input length {} exceeds maximum {MAX_INPUT_BYTES}",
                input.len()
            ),
        ));
    }
    let trimmed = input.trim();
    let mut digits = String::with_capacity(trimmed.len());
    let mut forced_boundaries = Vec::<usize>::new();
    let mut raw_end_for_digits = Vec::<usize>::with_capacity(trimmed.len() + 1);
    raw_end_for_digits.push(0);
    let mut last_was_sep = false;
    let mut starts_with_sep = false;

    for (raw_idx, raw_ch) in trimmed.char_indices() {
        if ('2'..='9').contains(&raw_ch) {
            digits.push(raw_ch);
            raw_end_for_digits.push(raw_idx + raw_ch.len_utf8());
            last_was_sep = false;
        } else if matches!(raw_ch, '1' | '\'' | '-') {
            if raw_idx == 0 {
                starts_with_sep = true;
            }
            if let Some(last_end) = raw_end_for_digits.last_mut() {
                *last_end = raw_idx + raw_ch.len_utf8();
            }
            if !last_was_sep {
                forced_boundaries.push(digits.len());
                last_was_sep = true;
            }
        } else {
            return Err(PinyinError::new(
                PinyinErrorKind::InvalidCharacter,
                format!("invalid T9 character: {raw_ch}"),
            ));
        }
    }
    if digits.is_empty() {
        return Err(PinyinError::new(
            PinyinErrorKind::Empty,
            "T9 digit input must not be empty",
        ));
    }
    if starts_with_sep {
        return Err(PinyinError::new(
            PinyinErrorKind::CannotSegment,
            format!("T9 input cannot start with separator: {trimmed}"),
        ));
    }
    Ok(ParsedT9Input {
        digits,
        forced_boundaries,
        raw_end_for_digits,
        total_raw_bytes: trimmed.len(),
        ends_with_separator: last_was_sep,
    })
}

/// Unigram Mandarin syllable log-prior table (sorted ASCII by syllable name) to give common
/// syllables (`shi, de, yi, bu, le, ni, hao, wo, zhe, zhong, guo, cao, xi, ...`) priority
/// ahead of obscure syllables (`cen, nou, miu, ng, ...`) before lexicon lattice scoring.
const MANDARIN_SYLLABLE_PRIORS: &[(&str, f32)] = &[
    ("a", -4.4), ("ai", -2.5), ("an", -2.3), ("ang", -5.2), ("ao", -3.9),
    ("ba", -2.1), ("bai", -2.6), ("ban", -2.3), ("bang", -3.1), ("bao", -2.2),
    ("bei", -2.2), ("ben", -2.4), ("beng", -4.5), ("bi", -2.2), ("bian", -2.2),
    ("biang", -7.2), ("biao", -2.8), ("bie", -2.9), ("bin", -4.3), ("bing", -2.7),
    ("bo", -2.8), ("bu", -1.2),
    ("ca", -4.8), ("cai", -2.5), ("can", -3.3), ("cang", -3.9), ("cao", -2.8),
    ("ce", -3.0), ("cei", -6.8), ("cen", -6.2), ("ceng", -3.6), ("cha", -2.7),
    ("chai", -3.9), ("chan", -2.7), ("chang", -2.2), ("chao", -2.9), ("che", -2.8),
    ("chen", -2.7), ("cheng", -1.9), ("chi", -2.5), ("chong", -2.5), ("chou", -3.5),
    ("chu", -2.0), ("chua", -7.0), ("chuai", -5.2), ("chuan", -2.7), ("chuang", -3.1),
    ("chui", -3.8), ("chun", -3.5), ("chuo", -4.8), ("ci", -2.4), ("cong", -2.6),
    ("cou", -5.0), ("cu", -4.0), ("cuan", -5.2), ("cui", -3.6), ("cun", -3.1),
    ("cuo", -3.3),
    ("da", -1.7), ("dai", -2.2), ("dan", -2.0), ("dang", -2.1), ("dao", -1.4),
    ("de", -0.8), ("dei", -5.6), ("den", -7.0), ("deng", -2.3), ("di", -1.7),
    ("dia", -6.6), ("dian", -2.0), ("diao", -3.0), ("die", -3.7), ("ding", -2.2),
    ("diu", -4.6), ("dong", -2.1), ("dou", -1.8), ("du", -2.1), ("duan", -2.6),
    ("dui", -1.8), ("dun", -3.6), ("duo", -1.9),
    ("e", -4.3), ("ei", -5.9), ("en", -4.2), ("eng", -6.9), ("er", -1.9),
    ("fa", -1.8), ("fan", -2.2), ("fang", -2.0), ("fei", -2.4), ("fen", -2.1),
    ("feng", -2.5), ("fiao", -7.2), ("fo", -4.2), ("fou", -3.4), ("fu", -1.9),
    ("ga", -5.1), ("gai", -2.5), ("gan", -2.4), ("gang", -2.8), ("gao", -2.2),
    ("ge", -1.3), ("gei", -2.6), ("gen", -2.7), ("geng", -2.5), ("gong", -1.9),
    ("gou", -2.6), ("gu", -2.2), ("gua", -3.7), ("guai", -3.6), ("guan", -2.0),
    ("guang", -2.5), ("gui", -2.5), ("gun", -4.1), ("guo", -1.4),
    ("ha", -3.3), ("hai", -1.8), ("han", -2.5), ("hang", -2.9), ("hao", -1.5),
    ("he", -1.4), ("hei", -3.8), ("hen", -2.0), ("heng", -3.8), ("hm", -7.5),
    ("hng", -7.5), ("hong", -2.6), ("hou", -1.8), ("hu", -2.2), ("hua", -2.1),
    ("huai", -3.2), ("huan", -2.2), ("huang", -2.6), ("hui", -1.6), ("hun", -3.3),
    ("huo", -1.9),
    ("ji", -1.4), ("jia", -1.6), ("jian", -1.7), ("jiang", -2.2), ("jiao", -2.1),
    ("jie", -1.8), ("jin", -1.8), ("jing", -1.7), ("jiong", -5.1), ("jiu", -1.6),
    ("ju", -2.0), ("juan", -3.7), ("jue", -2.4), ("jun", -2.8),
    ("ka", -3.4), ("kai", -2.0), ("kan", -1.8), ("kang", -3.2), ("kao", -2.8),
    ("ke", -1.5), ("kei", -6.5), ("ken", -3.4), ("keng", -4.6), ("kong", -2.6),
    ("kou", -2.5), ("ku", -2.9), ("kua", -3.8), ("kuai", -2.6), ("kuan", -3.3),
    ("kuang", -3.2), ("kui", -3.8), ("kun", -3.5), ("kuo", -3.7),
    ("la", -2.6), ("lai", -1.6), ("lan", -2.9), ("lang", -3.3), ("lao", -2.4),
    ("le", -1.0), ("lei", -2.7), ("leng", -3.6), ("li", -1.5), ("lia", -4.6),
    ("lian", -2.2), ("liang", -2.3), ("liao", -2.5), ("lie", -3.2), ("lin", -2.7),
    ("ling", -2.3), ("liu", -2.4), ("lo", -6.8), ("long", -3.0), ("lou", -3.5),
    ("lu", -2.3), ("luan", -3.8), ("lun", -2.8), ("luo", -2.7), ("lv", -3.0),
    ("lve", -4.0),
    ("m", -7.5), ("ma", -2.0), ("mai", -2.8), ("man", -2.7), ("mang", -3.6),
    ("mao", -3.1), ("me", -2.1), ("mei", -1.8), ("men", -1.5), ("meng", -2.9),
    ("mi", -2.5), ("mian", -2.3), ("miao", -3.4), ("mie", -4.2), ("min", -2.6),
    ("ming", -2.0), ("miu", -6.0), ("mo", -2.4), ("mou", -3.4), ("mu", -2.4),
    ("n", -7.5), ("na", -2.0), ("nai", -3.4), ("nan", -2.4), ("nang", -5.2),
    ("nao", -3.4), ("ne", -2.5), ("nei", -2.3), ("nen", -5.5), ("neng", -1.9),
    ("ng", -7.5), ("ni", -1.5), ("nian", -1.9), ("niang", -3.9), ("niao", -4.1),
    ("nie", -4.5), ("nin", -3.2), ("ning", -3.4), ("niu", -3.4), ("nong", -3.1),
    ("nou", -6.9), ("nu", -3.9), ("nuan", -4.3), ("nuo", -4.2), ("nv", -3.1),
    ("nve", -5.0),
    ("o", -5.1), ("ou", -4.0),
    ("pa", -3.2), ("pai", -2.9), ("pan", -3.0), ("pang", -3.8), ("pao", -3.3),
    ("pei", -3.0), ("pen", -4.5), ("peng", -3.1), ("pi", -2.8), ("pian", -2.9),
    ("piao", -3.4), ("pie", -4.8), ("pin", -2.8), ("ping", -2.4), ("po", -3.2),
    ("pou", -5.8), ("pu", -2.9),
    ("qi", -1.6), ("qia", -4.3), ("qian", -1.9), ("qiang", -2.6), ("qiao", -3.1),
    ("qie", -2.5), ("qin", -2.9), ("qing", -1.9), ("qiong", -4.3), ("qiu", -2.5),
    ("qu", -1.8), ("quan", -2.4), ("que", -2.6), ("qun", -3.3),
    ("ran", -2.5), ("rang", -2.3), ("rao", -4.0), ("re", -2.8), ("ren", -1.3),
    ("reng", -3.8), ("ri", -2.3), ("rong", -2.7), ("rou", -3.6), ("ru", -2.0),
    ("rua", -7.2), ("ruan", -3.1), ("rui", -3.8), ("run", -4.2), ("ruo", -3.5),
    ("sa", -4.3), ("sai", -3.7), ("san", -2.2), ("sang", -4.9), ("sao", -4.2),
    ("se", -2.7), ("sen", -4.7), ("seng", -5.6), ("sha", -3.4), ("shai", -4.6),
    ("shan", -2.5), ("shang", -1.4), ("shao", -2.5), ("she", -2.3), ("shei", -4.2),
    ("shen", -1.9), ("sheng", -1.9), ("shi", -0.7), ("shou", -2.0), ("shu", -1.9),
    ("shua", -4.4), ("shuai", -4.0), ("shuan", -5.2), ("shuang", -3.3), ("shui", -2.3),
    ("shun", -3.4), ("shuo", -1.7), ("si", -2.2), ("song", -2.9), ("sou", -3.5),
    ("su", -2.5), ("suan", -3.2), ("sui", -2.5), ("sun", -3.7), ("suo", -2.0),
    ("ta", -1.6), ("tai", -2.0), ("tan", -2.7), ("tang", -3.1), ("tao", -2.7),
    ("te", -2.6), ("tei", -6.9), ("teng", -3.8), ("ti", -2.0), ("tian", -1.8),
    ("tiao", -2.5), ("tie", -3.7), ("ting", -2.2), ("tong", -1.9), ("tou", -2.4),
    ("tu", -2.5), ("tuan", -3.2), ("tui", -2.9), ("tun", -4.3), ("tuo", -3.1),
    ("wa", -3.4), ("wai", -2.7), ("wan", -2.1), ("wang", -2.1), ("wei", -1.4),
    ("wen", -2.0), ("weng", -4.9), ("wo", -1.2), ("wu", -1.8),
    ("xi", -1.7), ("xia", -1.7), ("xian", -1.8), ("xiang", -1.6), ("xiao", -1.8),
    ("xie", -2.0), ("xin", -1.8), ("xing", -1.7), ("xiong", -3.4), ("xiu", -2.7),
    ("xu", -2.1), ("xuan", -2.7), ("xue", -2.2), ("xun", -2.9),
    ("ya", -2.5), ("yan", -2.0), ("yang", -2.0), ("yao", -1.5), ("ye", -1.6),
    ("yi", -1.0), ("yin", -1.9), ("ying", -2.0), ("yo", -5.2), ("yong", -1.9),
    ("you", -1.3), ("yu", -1.6), ("yuan", -2.0), ("yue", -2.1), ("yun", -2.6),
    ("za", -3.7), ("zai", -1.3), ("zan", -3.2), ("zang", -4.2), ("zao", -2.6),
    ("ze", -2.5), ("zei", -4.8), ("zen", -2.6), ("zeng", -3.3), ("zha", -3.2),
    ("zhai", -3.9), ("zhan", -2.3), ("zhang", -2.0), ("zhao", -2.3), ("zhe", -1.2),
    ("zhei", -5.6), ("zhen", -2.1), ("zheng", -1.8), ("zhi", -1.2), ("zhong", -1.5),
    ("zhou", -2.3), ("zhu", -1.9), ("zhua", -4.7), ("zhuai", -5.6), ("zhuan", -2.6),
    ("zhuang", -2.7), ("zhui", -3.3), ("zhun", -3.1), ("zhuo", -3.5), ("zi", -1.7),
    ("zong", -2.4), ("zou", -2.5), ("zu", -2.4), ("zuan", -4.4), ("zui", -2.3),
    ("zun", -4.0), ("zuo", -1.7),
];

fn mandarin_syllable_prior(syl: &str) -> f32 {
    MANDARIN_SYLLABLE_PRIORS
        .binary_search_by_key(&syl, |&(key, _)| key)
        .map_or(-7.5, |idx| MANDARIN_SYLLABLE_PRIORS[idx].1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PinyinTable;

    fn full_sample_table() -> PinyinTable {
        let mut all: Vec<String> = MANDARIN_SYLLABLE_PRIORS
            .iter()
            .map(|(s, _)| (*s).to_owned())
            .collect();
        all.push("zh".to_owned());
        all.push("ch".to_owned());
        all.push("sh".to_owned());
        all.push("i".to_owned());
        PinyinTable::new_full_pinyin(all).expect("valid Mandarin table")
    }

    #[test]
    fn t9_trie_stays_under_16kb_for_full_mandarin_table() {
        let table = full_sample_table();
        let bytes = table.t9().heap_bytes();
        assert!(
            bytes < 16 * 1024,
            "T9Trie heap footprint {bytes} bytes must stay under 16 KB"
        );
    }

    #[test]
    fn t9_letter_and_pinyin_digit_conversion_works() {
        assert_eq!(letter_to_t9_digit('a'), Some(b'2'));
        assert_eq!(letter_to_t9_digit('v'), Some(b'8'));
        assert_eq!(letter_to_t9_digit('z'), Some(b'9'));
        assert_eq!(pinyin_to_t9_digits("ni hao").unwrap(), "64'426");
        assert_eq!(pinyin_to_t9_continuous("ni hao").unwrap(), "64426");
        assert_eq!(pinyin_to_t9_continuous("lve").unwrap(), "583");
    }

    #[test]
    fn graph_and_sidebar_cover_64426_lve_separators_and_tail_completion() {
        let table = full_sample_table();
        let trie = table.t9();
        let w = T9Weights::default();

        // 64426 -> ni/mi at offset 0, hao/gao/han/gan at offset 2
        let g = trie.build_graph("64426", w).unwrap();
        assert_eq!(g.digit_len(), 5);
        assert!(g
            .edges_at(0)
            .iter()
            .any(|e| e.end_digit == 2 && e.syllable == "ni" && e.kind == T9EdgeKind::FullSyllable));
        assert!(g
            .edges_at(0)
            .iter()
            .any(|e| e.end_digit == 2 && e.syllable == "mi" && e.kind == T9EdgeKind::FullSyllable));
        assert!(g
            .edges_at(2)
            .iter()
            .any(|e| e.end_digit == 5 && e.syllable == "hao" && e.kind == T9EdgeKind::FullSyllable));

        let sidebar = trie.sidebar_candidates(&g);
        let syls: Vec<&str> = sidebar.iter().map(|s| s.syllable.as_str()).collect();
        assert!(syls.contains(&"ni"), "sidebar={syls:?}");
        assert!(syls.contains(&"mi"), "sidebar={syls:?}");
        assert_eq!(
            sidebar.iter().find(|s| s.syllable == "ni").unwrap().consumed_digits,
            2
        );

        // 583 covers lve via 'v' -> 8
        let g_lve = trie.build_graph("583", w).unwrap();
        assert!(g_lve
            .edges_at(0)
            .iter()
            .any(|e| e.end_digit == 3 && e.syllable == "lve"));

        // Separator '1' or '\'' blocks cross-boundary merging: 94126 (xi'an = 94 + 1 + 26)
        // must not merge across index 2.
        let g_sep = trie.build_graph("94126", w).unwrap();
        assert_eq!(g_sep.forced_boundaries(), &[2]);
        assert!(g_sep
            .edges_at(0)
            .iter()
            .all(|e| e.end_digit <= 2));
        assert!(g_sep
            .edges_at(2)
            .iter()
            .any(|e| e.end_digit == 4 && e.syllable == "an" && e.end_raw_byte == 5));
        assert_eq!(
            g_sep
                .edges_at(0)
                .iter()
                .find(|e| e.kind == T9EdgeKind::FullSyllable && e.syllable == "xi")
                .unwrap()
                .end_raw_byte,
            3,
            "trailing '1' separator is included in consumed raw byte count"
        );

        // Unfinished tail 6442 -> ha/ga at 2..4 plus TailCompletion to hao/gao when no trailing separator
        let g_tail = trie.build_graph("6442", w).unwrap();
        assert!(g_tail.edges_at(2).iter().any(|e| {
            e.syllable == "hao" && matches!(e.kind, T9EdgeKind::TailCompletion { added_digits: 1 })
        }));
        let g_tail_closed = trie.build_graph("64421", w).unwrap();
        assert!(!g_tail_closed.edges_at(2).iter().any(|e| {
            matches!(e.kind, T9EdgeKind::TailCompletion { .. })
        }));

        // Long input (> 12 digits): shiyanjidizhebian (19 digits)
        let long_digits = pinyin_to_t9_continuous("shiyanjidizhebian").unwrap();
        assert!(long_digits.len() > 12);
        let g_long = trie.build_graph(&long_digits, w).unwrap();
        assert_eq!(g_long.digit_len(), long_digits.len());
    }

    #[test]
    fn sidebar_distinguishes_kinds_and_trailing_apostrophe_closes_tail_completion() {
        let table = full_sample_table();
        let trie = table.t9();
        let w = T9Weights::default();

        // "94264" matches FullSyllable ("zhao"/"xian"/etc.), DigraphInitial ("zh"), and SingleInitial ("w"/"x"/"y"/"z").
        let g_init = trie.build_graph("94264", w).unwrap();
        let sidebar = trie.sidebar_candidates(&g_init);
        assert!(
            sidebar.iter().any(|s| s.kind == T9SidebarKind::FullSyllable),
            "sidebar={sidebar:?}"
        );
        let zh = sidebar
            .iter()
            .find(|s| s.syllable == "zh")
            .expect("zh digraph initial");
        assert_eq!(zh.kind, T9SidebarKind::DigraphInitial);
        let z = sidebar
            .iter()
            .find(|s| s.syllable == "z")
            .expect("z single initial");
        assert_eq!(z.kind, T9SidebarKind::SingleInitial);

        // Trailing `'` on a 6-digit input preserves total_raw_bytes == 7 and suppresses all TailCompletion edges.
        let g_closed = trie.build_graph("785432'", w).unwrap();
        assert!(g_closed.ends_with_separator());
        assert_eq!(g_closed.total_raw_bytes(), 7);
        assert_eq!(g_closed.digit_len(), 6);
        assert_eq!(g_closed.raw_end_for_digit(6), 7);
        for pos in 0..g_closed.digit_len() {
            assert!(
                !g_closed
                    .edges_at(pos)
                    .iter()
                    .any(|e| matches!(e.kind, T9EdgeKind::TailCompletion { .. })),
                "unexpected TailCompletion edge at pos {pos}: {:?}",
                g_closed.edges_at(pos)
            );
        }
    }

    #[test]
    fn t9_zero_initial_vowels_and_expanded_initials_cover_an_quan_and_xu() {
        let table = full_sample_table();
        let trie = table.t9();
        let w = T9Weights::default();

        // Zero-initial vowels a/e/o are emitted as SingleInitial edges on digits 2/3/6.
        let g27 = trie.build_graph("27", w).unwrap();
        assert!(
            g27.edges_at(0)
                .iter()
                .any(|e| e.kind == T9EdgeKind::SingleInitial && e.matched_token == "a" && e.syllable == "an"),
            "digit 2 must expand zero-initial 'a' -> 'an'"
        );
        assert!(
            g27.edges_at(1)
                .iter()
                .any(|e| e.kind == T9EdgeKind::SingleInitial && e.matched_token == "q" && e.syllable == "quan"),
            "digit 7 must expand initial 'q' -> 'quan' for 27 安全"
        );
        // Sidebar must not duplicate full syllable 'a' with single initial 'a'.
        let sidebar_27 = trie.sidebar_candidates(&g27);
        assert_eq!(
            sidebar_27.iter().filter(|s| s.syllable == "a").count(),
            1,
            "sidebar must not duplicate 'a': {sidebar_27:?}"
        );

        let g36 = trie.build_graph("36", w).unwrap();
        assert!(
            g36.edges_at(0)
                .iter()
                .any(|e| e.kind == T9EdgeKind::SingleInitial && e.matched_token == "e" && e.syllable == "er"),
            "digit 3 must expand zero-initial 'e' -> 'er'"
        );
        assert!(
            g36.edges_at(1)
                .iter()
                .any(|e| e.kind == T9EdgeKind::SingleInitial && e.matched_token == "o" && e.syllable == "ou"),
            "digit 6 must expand zero-initial 'o' -> 'ou'"
        );

        let g2995 = trie.build_graph("2995", w).unwrap();
        assert!(
            g2995
                .edges_at(1)
                .iter()
                .any(|e| e.kind == T9EdgeKind::SingleInitial && e.matched_token == "x" && e.syllable == "xu"),
            "digit 9 must expand initial 'x' -> 'xu' for 4-digit jianpin 2995"
        );
    }

    #[test]
    fn t9_slot_constraint_filters_overlapping_edges_handles_separators_and_ignores_invalid() {
        let table = full_sample_table();
        let trie = table.t9();
        let w = T9Weights::default();

        // Direct predicate checks for non-overlapping, exact match, partial overlap, and mismatch.
        let mk_edge = |start_digit, end_digit, syllable: &str| T9Edge {
            start_digit,
            end_digit,
            start_raw_byte: start_digit,
            end_raw_byte: end_digit,
            syllable: syllable.to_owned(),
            matched_token: syllable.to_owned(),
            kind: T9EdgeKind::FullSyllable,
            penalty: 0.0,
            prior: -2.0,
        };
        let pin = [T9SlotConstraint {
            start_digit: 7,
            end_digit: 9,
            syllable: "ku".to_owned(),
        }];
        assert!(t9_edge_allowed(&mk_edge(5, 7, "ci"), &pin));
        assert!(t9_edge_allowed(&mk_edge(9, 11, "ji"), &pin));
        assert!(t9_edge_allowed(&mk_edge(7, 9, "ku"), &pin));
        assert!(!t9_edge_allowed(&mk_edge(7, 9, "ju"), &pin));
        assert!(!t9_edge_allowed(&mk_edge(6, 8, "hu"), &pin));
        assert!(!t9_edge_allowed(&mk_edge(7, 8, "k"), &pin));
        assert!(!t9_edge_allowed(&mk_edge(6, 9, "hui"), &pin));

        // 9-digit sequence with constraint on [7, 9) = " KU " (trimmed + lowercased).
        let g = trie
            .build_graph_constrained(
                "542482458",
                w,
                &[T9SlotConstraint {
                    start_digit: 7,
                    end_digit: 9,
                    syllable: " KU ".to_owned(),
                }],
            )
            .unwrap();
        let edges_at_7 = g.edges_at(7);
        assert!(
            edges_at_7
                .iter()
                .all(|e| e.start_digit == 7 && e.end_digit == 9 && e.syllable == "ku"),
            "all edges overlapping [7,9) must match ku: {edges_at_7:?}"
        );
        assert!(
            edges_at_7
                .iter()
                .any(|e| e.kind == T9EdgeKind::FullSyllable && e.syllable == "ku")
        );
        // No earlier edge may cross into digit 7..9.
        for pos in 0..7 {
            assert!(
                g.edges_at(pos).iter().all(|e| e.end_digit <= 7),
                "pos {pos} had edge crossing [7,9): {:?}",
                g.edges_at(pos)
            );
        }
        // Unconstrained prefix positions stay intact.
        assert!(
            g.edges_at(0)
                .iter()
                .any(|e| e.end_digit == 2 && e.syllable == "ji")
        );

        // Separator `'` decouples raw byte offset from pure digit coordinates:
        // "94'2642" has pure digits "942642" (len 6); [2, 4) is "26" (raw bytes 3..5).
        let g_sep = trie
            .build_graph_constrained(
                "94'2642",
                w,
                &[T9SlotConstraint {
                    start_digit: 2,
                    end_digit: 4,
                    syllable: "an".to_owned(),
                }],
            )
            .unwrap();
        let sep_at_2 = g_sep.edges_at(2);
        assert!(
            sep_at_2
                .iter()
                .any(|e| e.start_digit == 2 && e.end_digit == 4 && e.syllable == "an" && e.start_raw_byte == 3 && e.end_raw_byte == 5),
            "separator pure digit constraint mismatch: {sep_at_2:?}"
        );
        assert!(
            sep_at_2
                .iter()
                .all(|e| e.end_digit == 4 && e.syllable == "an"),
            "conflicting edges at [2,4) must be filtered out: {sep_at_2:?}"
        );

        // Out-of-bounds, reversed, empty, and non-ASCII constraints are safely ignored.
        let g_unconstrained = trie.build_graph("64426", w).unwrap();
        let g_invalid = trie
            .build_graph_constrained(
                "64426",
                w,
                &[
                    T9SlotConstraint {
                        start_digit: 2,
                        end_digit: 9, // out of bounds (n = 5)
                        syllable: "hao".to_owned(),
                    },
                    T9SlotConstraint {
                        start_digit: 3,
                        end_digit: 3, // empty span
                        syllable: "ha".to_owned(),
                    },
                    T9SlotConstraint {
                        start_digit: 4,
                        end_digit: 2, // reversed
                        syllable: "ha".to_owned(),
                    },
                    T9SlotConstraint {
                        start_digit: 0,
                        end_digit: 2,
                        syllable: "12!".to_owned(), // non-ASCII letters
                    },
                ],
            )
            .unwrap();
        for pos in 0..g_unconstrained.digit_len() {
            assert_eq!(g_invalid.edges_at(pos), g_unconstrained.edges_at(pos));
        }
    }
}
