//! Runtime lookup and scoring over `assets/lexicon/cnime-structured-adjacency.tsv` (docs/170).
//!
//! Provides uniform log-scale PMI adjustments from bilateral `StructuredContextSlots`
//! extracted by `ime-context`. Never hardcodes candidate words or raw pinyin strings.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use ime_context::{SlotSide, StructuredContextSlots};

const BUILTIN_STRUCTURED_ADJACENCY_TSV: &str =
    include_str!("../../../../assets/lexicon/cnime-structured-adjacency.tsv");

const MIN_TOTAL_SCORE: f32 = -5.5;
const MAX_TOTAL_SCORE: f32 = 7.5;
const SUBTERM_DECAY: f32 = 0.95;

#[derive(Debug, Default)]
pub struct StructuredAdjacencyTable {
    left: HashMap<String, HashMap<String, f32>>,
    right: HashMap<String, HashMap<String, f32>>,
    clause: HashMap<String, HashMap<String, f32>>,
}

impl StructuredAdjacencyTable {
    pub fn parse(input: &str) -> Result<Self, &'static str> {
        let mut table = Self::default();
        for line in input.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = line.split('\t').collect();
            let [slot_key, side, _occ, entries] = parts[..] else {
                return Err("invalid structured adjacency row");
            };
            if slot_key.is_empty() || entries.is_empty() {
                return Err("empty structured adjacency key or entries");
            }
            let mut map = HashMap::new();
            for item in entries.split(',') {
                let (term, val) = item
                    .split_once(':')
                    .ok_or("invalid structured adjacency score entry")?;
                let parsed = val
                    .parse::<i32>()
                    .map_err(|_| "invalid structured adjacency score integer")?;
                map.insert(term.to_owned(), parsed as f32 / 100.0);
            }
            match side {
                "L" => {
                    table.left.insert(slot_key.to_owned(), map);
                }
                "R" => {
                    table.right.insert(slot_key.to_owned(), map);
                }
                "C" => {
                    table.clause.insert(slot_key.to_owned(), map);
                }
                _ => return Err("invalid structured adjacency side"),
            }
        }
        if table.left.is_empty() {
            return Err("empty structured adjacency left table");
        }
        Ok(table)
    }

    fn slot_map(&self, side: SlotSide, key: &str) -> Option<&HashMap<String, f32>> {
        match side {
            SlotSide::Left => self.left.get(key),
            SlotSide::Right => self.right.get(key),
            SlotSide::Clause => self.clause.get(key),
        }
    }

    #[must_use]
    pub fn score_candidate(
        &self,
        slots: &StructuredContextSlots,
        term: &str,
        sub_terms: &[String],
    ) -> f32 {
        if slots.active_slots.is_empty() || term.is_empty() {
            return 0.0;
        }
        let mut direct = 0.0_f32;
        let mut has_direct = false;
        for slot in &slots.active_slots {
            if let Some(val) = self
                .slot_map(slot.side, &slot.key)
                .and_then(|m| m.get(term))
            {
                direct += slot.weight * *val;
                has_direct = true;
            }
        }
        if has_direct || sub_terms.len() < 2 {
            return direct.clamp(MIN_TOTAL_SCORE, MAX_TOTAL_SCORE);
        }

        let mut boundary = 0.0_f32;
        let first_term = &sub_terms[0];
        let last_term = &sub_terms[sub_terms.len() - 1];
        for slot in &slots.active_slots {
            match slot.side {
                SlotSide::Left | SlotSide::Clause => {
                    if let Some(val) = self
                        .slot_map(slot.side, &slot.key)
                        .and_then(|m| m.get(first_term))
                    {
                        boundary += SUBTERM_DECAY * slot.weight * *val;
                    }
                }
                SlotSide::Right => {
                    if let Some(val) = self
                        .slot_map(slot.side, &slot.key)
                        .and_then(|m| m.get(last_term))
                    {
                        boundary += SUBTERM_DECAY * slot.weight * *val;
                    }
                }
            }
        }
        boundary.clamp(MIN_TOTAL_SCORE, MAX_TOTAL_SCORE)
    }

    #[must_use]
    pub fn has_any_slot(&self, slots: &StructuredContextSlots) -> bool {
        slots
            .active_slots
            .iter()
            .any(|s| self.slot_map(s.side, &s.key).is_some())
    }

    #[must_use]
    pub fn positive_only_score(
        &self,
        slots: &StructuredContextSlots,
        term: &str,
        sub_terms: &[String],
    ) -> f32 {
        self.score_candidate(slots, term, sub_terms).max(0.0)
    }

    #[must_use]
    pub fn positive_two_char_terms(
        &self,
        slots: &StructuredContextSlots,
        min_weighted_score: f32,
    ) -> Vec<&str> {
        let mut out = Vec::new();
        let mut seen = HashSet::<&str>::new();
        for slot in &slots.active_slots {
            if !matches!(slot.side, SlotSide::Left | SlotSide::Right) {
                continue;
            }
            let Some(map) = self.slot_map(slot.side, &slot.key) else {
                continue;
            };
            for (term, val) in map {
                if slot.weight * *val >= min_weighted_score
                    && term.chars().count() == 2
                    && seen.insert(term.as_str())
                {
                    out.push(term.as_str());
                }
            }
        }
        out
    }
}

static BUILTIN_TABLE: OnceLock<StructuredAdjacencyTable> = OnceLock::new();

pub fn global_table() -> &'static StructuredAdjacencyTable {
    BUILTIN_TABLE.get_or_init(|| {
        StructuredAdjacencyTable::parse(BUILTIN_STRUCTURED_ADJACENCY_TSV)
            .expect("valid builtin cnime-structured-adjacency.tsv")
    })
}

#[must_use]
pub fn score_candidate(
    slots: &StructuredContextSlots,
    term: &str,
    sub_terms: &[String],
) -> f32 {
    global_table().score_candidate(slots, term, sub_terms)
}

#[must_use]
pub fn positive_only_score(
    slots: &StructuredContextSlots,
    term: &str,
    sub_terms: &[String],
) -> f32 {
    global_table().positive_only_score(slots, term, sub_terms)
}

#[must_use]
pub fn has_any_slot(slots: &StructuredContextSlots) -> bool {
    global_table().has_any_slot(slots)
}

#[must_use]
pub fn positive_two_char_terms(
    slots: &StructuredContextSlots,
    min_weighted_score: f32,
) -> Vec<&'static str> {
    global_table().positive_two_char_terms(slots, min_weighted_score)
}
