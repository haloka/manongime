//! Bounded, memory-only association evidence learned from sentence-disjoint corpus windows.
use serde::Deserialize;
use std::collections::HashMap;
use std::io;
use std::sync::Mutex;

#[derive(Deserialize)]
pub(super) struct WordAssociationData {
    schema: String,
    words: Vec<String>,
    totals: Vec<u32>,
    context_tokens: u64,
    window_tokens: u32,
    edges: Vec<[u32; 3]>,
    #[serde(default)]
    noun_contexts: Option<Vec<u32>>,
    #[serde(default)]
    content_words: Option<Vec<u32>>,
}

pub(super) struct WordAssociations {
    words: HashMap<String, u16>,
    scores: HashMap<u32, f32>,
    neighbors: Vec<Vec<(u16, f32)>>,
    indirect_cache: Mutex<HashMap<u32, f32>>,
    noun_contexts: Vec<bool>,
    content_words: Vec<bool>,
}

impl WordAssociations {
    pub fn from_data(data: WordAssociationData) -> io::Result<Self> {
        if data.schema != "cnime-word-association-v1"
            || data.words.len() > 65535
            || data.words.len() != data.totals.len()
            || data.context_tokens == 0
            || !(1..=8).contains(&data.window_tokens)
            || data.edges.len() > 2_000_000
            || data.totals.iter().map(|n| u64::from(*n)).sum::<u64>() != data.context_tokens
        {
            return Err(io::Error::other("invalid word association dimensions"));
        }
        let mask = |ids: Option<Vec<u32>>| -> io::Result<Vec<bool>> {
            let Some(ids) = ids else {
                return Ok(vec![true; data.words.len()]);
            };
            let mut values = vec![false; data.words.len()];
            for id in ids {
                if id as usize >= values.len() || values[id as usize] {
                    return Err(io::Error::other("invalid association role mask"));
                }
                values[id as usize] = true;
            }
            Ok(values)
        };
        let noun_contexts = mask(data.noun_contexts)?;
        let content_words = mask(data.content_words)?;
        let mut words = HashMap::new();
        for (i, word) in data.words.into_iter().enumerate() {
            if !(2..=8).contains(&word.chars().count()) || words.insert(word, i as u16).is_some() {
                return Err(io::Error::other("invalid or duplicate association word"));
            }
        }
        let mut scores = HashMap::new();
        let mut neighbors = vec![Vec::new(); data.totals.len()];
        for [left, right, count] in data.edges {
            let (left, right) = (left as usize, right as usize);
            if left >= data.totals.len()
                || right >= data.totals.len()
                || left == right
                || count < 3
                || count > data.totals[left]
                || data.totals[left] < 64
                || data.totals[right] < 64
            {
                return Err(io::Error::other("invalid association observation"));
            }
            let lower = super::quantity_syntax::interval(
                u64::from(count),
                u64::from(data.totals[left]),
                1.96,
            )
            .0;
            let chance = f64::from(data.totals[right]) / data.context_tokens as f64
                * f64::from(2 * data.window_tokens);
            let gain = (lower.max(1e-30) / chance).ln().clamp(0.0, 3.0) * 0.75;
            if scores
                .insert(((left as u32) << 16) | right as u32, gain as f32)
                .is_some()
            {
                return Err(io::Error::other("duplicate association edge"));
            }
            neighbors[left].push((right as u16, gain as f32));
            if neighbors[left].len() > 32 {
                return Err(io::Error::other("association neighborhood exceeds bound"));
            }
        }
        for entries in &mut neighbors {
            entries.sort_by_key(|(id, _)| *id);
        }
        Ok(Self {
            words,
            scores,
            neighbors,
            indirect_cache: Mutex::new(HashMap::new()),
            noun_contexts,
            content_words,
        })
    }
    pub fn bonus(&self, previous: &str, next: &str) -> f32 {
        let Some(left) = self.words.get(previous) else {
            return 0.0;
        };
        let Some(right) = self.words.get(next) else {
            return 0.0;
        };
        if !self.noun_contexts[*left as usize] || !self.content_words[*right as usize] {
            return 0.0;
        }
        let key = (u32::from(*left) << 16) | u32::from(*right);
        if let Some(score) = self.scores.get(&key) {
            return *score;
        }
        if left == right {
            return 0.0;
        }
        let mut cache = self
            .indirect_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(score) = cache.get(&key) {
            return *score;
        }
        let (a, b) = (
            &self.neighbors[*left as usize],
            &self.neighbors[*right as usize],
        );
        let (mut i, mut j, mut shared, mut support) = (0, 0, 0, 0.0_f32);
        while i < a.len() && j < b.len() {
            match a[i].0.cmp(&b[j].0) {
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
                std::cmp::Ordering::Equal => {
                    shared += 1;
                    support += a[i].1.min(b[j].1);
                    i += 1;
                    j += 1;
                }
            }
        }
        // A shared generic word alone is insufficient. This is weaker, undirected
        // affinity evidence; direct observed links retain their own directional score.
        let score = if shared >= 2 {
            (support * 0.4).min(1.8)
        } else {
            0.0
        };
        if cache.len() == 4096 {
            cache.clear();
        }
        cache.insert(key, score);
        score
    }
    pub fn candidate_support(&self, candidate: &ime_lexicon::Candidate) -> f32 {
        candidate
            .terms
            .windows(2)
            .map(|w| self.bonus(&w[0], &w[1]))
            .sum()
    }
    pub fn can_rank_context(&self, candidate: &ime_lexicon::Candidate) -> bool {
        let Some(pair) = candidate.terms.windows(2).last() else {
            return false;
        };
        let Some(left) = self.words.get(&pair[0]) else {
            return false;
        };
        let Some(right) = self.words.get(&pair[1]) else {
            return false;
        };
        // Topic affinity must not replace a frequency-supported negative interpretation.
        // This is a conservative ranking fallback, not a lexical/POS reclassification.
        let polarity_sensitive = pair[1]
            .chars()
            .next()
            .is_some_and(|c| matches!(c, '不' | '没' | '未' | '勿' | '别' | '莫'));
        self.noun_contexts[*left as usize]
            && self.content_words[*right as usize]
            && !polarity_sensitive
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn observed_links_are_bounded_and_unknown_links_remain_neutral() {
        let data = WordAssociationData {
            schema: "cnime-word-association-v1".into(),
            words: vec!["甲法".into(), "乙音".into(), "丙词".into()],
            totals: vec![100, 100, 10000],
            context_tokens: 10200,
            window_tokens: 3,
            edges: vec![[0, 1, 20]],
            noun_contexts: None,
            content_words: None,
        };
        let model = WordAssociations::from_data(data).unwrap();
        assert!(model.bonus("甲法", "乙音") > 0.0 && model.bonus("甲法", "乙音") <= 2.25);
        assert_eq!(model.bonus("甲法", "丙词"), 0.0);
        assert_eq!(model.bonus("乙音", "甲法"), 0.0);
        assert_eq!(model.bonus("未知", "乙音"), 0.0);
    }
    #[test]
    fn indirect_affinity_requires_multiple_shared_observed_contexts() {
        let data = WordAssociationData {
            schema: "cnime-word-association-v1".into(),
            words: vec![
                "甲法".into(),
                "乙音".into(),
                "丙文".into(),
                "丁字".into(),
                "常词".into(),
            ],
            totals: vec![100, 100, 100, 100, 10000],
            context_tokens: 10400,
            window_tokens: 3,
            edges: vec![[0, 2, 80], [1, 2, 80], [0, 3, 80], [1, 3, 80]],
            noun_contexts: None,
            content_words: None,
        };
        let model = WordAssociations::from_data(data).unwrap();
        assert!(model.bonus("甲法", "乙音") > 0.5 && model.bonus("甲法", "乙音") <= 1.8);
        assert_eq!(model.bonus("甲法", "常词"), 0.0);
    }
}
