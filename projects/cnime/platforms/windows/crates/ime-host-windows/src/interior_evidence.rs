//! A bounded lane for same-boundary single-token homophones.
//! Admission and promotion use independent evidence; decoder scores remain untouched.
use super::{Evidence, ProductDecodeCandidate, QuantitySyntax, explicit_reference, interval};
use ime_lexicon::{Candidate, CandidateResolution, Lexicon};
use serde::Deserialize;
use std::{collections::HashMap, io};

#[derive(Deserialize)]
pub(super) struct Data {
    schema: String,
    words: Vec<String>,
    totals: Vec<u32>,
    rows: Vec<Vec<u32>>,
    minimum_count: u32,
}

pub(super) struct Interior {
    ids: HashMap<String, usize>,
    totals: Vec<u32>,
    rows: Vec<Vec<(u16, u32)>>,
    minimum_count: u32,
}

impl Interior {
    pub(super) fn from_data(data: Data) -> io::Result<Self> {
        if data.schema != "cnime-interior-evidence-v1"
            || data.words.len() > 10_000
            || data.words.len() != data.totals.len()
            || data.rows.len() != data.words.len()
            || data.rows.iter().map(Vec::len).sum::<usize>() > 2_000_000
            || !(2..=32).contains(&data.minimum_count)
            || data.words.iter().any(|w| w.chars().count() != 1)
            || data.totals.iter().any(|n| !(32..=100_000_000).contains(n))
        {
            return Err(io::Error::other("invalid interior evidence"));
        }
        let mut ids = HashMap::new();
        for (i, w) in data.words.into_iter().enumerate() {
            if ids.insert(w, i).is_some() {
                return Err(io::Error::other("duplicate interior word"));
            }
        }
        let mut rows = vec![Vec::new(); ids.len()];
        for (id, row) in data.rows.into_iter().enumerate() {
            if row.len() % 2 != 0 {
                return Err(io::Error::other("incomplete interior frame"));
            }
            for pair in row.chunks_exact(2) {
                let (key, n) = (pair[0], pair[1]);
                if key >= 128 * 128 || n < data.minimum_count || n > data.totals[id] {
                    return Err(io::Error::other("invalid interior frame"));
                }
                rows[id].push((key as u16, n));
            }
        }
        for row in &mut rows {
            row.sort_unstable_by_key(|entry| entry.0);
            if row.windows(2).any(|pair| pair[0].0 == pair[1].0) {
                return Err(io::Error::other("duplicate interior frame"));
            }
        }
        Ok(Self {
            ids,
            totals: data.totals,
            rows,
            minimum_count: data.minimum_count,
        })
    }

    fn support(&self, word: &str, left: u16, right: u16) -> Option<(u64, u64)> {
        let &id = self.ids.get(word)?;
        if left >= 128 || right >= 128 {
            return None;
        }
        let key = (left << 7) | right;
        let n = self.rows[id]
            .binary_search_by_key(&key, |entry| entry.0)
            .ok()
            .map_or(self.minimum_count - 1, |i| self.rows[id][i].1);
        // Missing frames were censored below the stored floor, never assume zero.
        Some((u64::from(n), u64::from(self.totals[id])))
    }

    fn gain(&self, good: &str, weak: &str, left: u16, right: u16) -> Option<f64> {
        let (a, an) = self.support(good, left, right)?;
        let (b, bn) = self.support(weak, left, right)?;
        if a < u64::from(self.minimum_count.max(3)) {
            return None;
        }
        Some((interval(a, an, 1.96).0 / interval(b, bn, 1.96).1).ln())
    }

    pub(super) fn recover(
        &self,
        syntax: &QuantitySyntax,
        lexicon: &Lexicon,
        choices: &mut Vec<ProductDecodeCandidate>,
        resolution: &CandidateResolution,
        base: &Candidate,
        raw: &str,
        context: &str,
        limit: usize,
    ) -> io::Result<bool> {
        if !(3..=12).contains(&base.terms.len()) || limit < 5 {
            return Ok(false);
        }
        let mut eligible = Vec::<(&Candidate, bool)>::new();
        let mut tags = HashMap::new();
        for candidate in resolution.candidates.iter().take(64) {
            if !Evidence::valid(candidate, raw)
                || candidate.term_pinyin != base.term_pinyin
                || candidate.terms.len() != base.terms.len()
            {
                continue;
            }
            let mut changes = candidate
                .terms
                .iter()
                .zip(&base.terms)
                .enumerate()
                .filter_map(|(i, (a, b))| (a != b).then_some(i));
            let Some(i) = changes.next() else {
                continue;
            };
            if changes.next().is_some()
                || i == 0
                || i + 1 >= base.terms.len()
                || base.terms[i].chars().count() != 1
                || candidate.terms[i].chars().count() != 1
                || base.terms[i - 1].chars().count() < 2
                || base.terms[i + 1].chars().count() < 2
            {
                continue;
            }
            let gap = f64::from(base.base_log_score() - candidate.base_log_score());
            if !gap.is_finite() || gap > 5.0 {
                continue;
            }
            let literal = explicit_reference(context, &candidate.term);
            let (left, right) = *tags.entry(i).or_insert_with(|| {
                let prefix = syntax.tokens(&base.terms[..i].concat());
                let suffix = syntax.tokens(&base.terms[i + 1..].concat());
                (
                    prefix.last().map_or(u16::MAX, |t| t.tag),
                    suffix.first().map_or(u16::MAX, |t| t.tag),
                )
            });
            let gain = self.gain(&candidate.terms[i], &base.terms[i], left, right);
            if !literal && gain.is_none_or(|g| g <= 2.0_f64.ln()) {
                continue;
            }
            let mentioned = affirmative_phrase(context, &candidate.term);
            let strong = gain.is_some_and(|g| g > gap.max(0.0) + 2.0_f64.ln());
            let mut lexical = false;
            if !literal && !mentioned {
                // A real neighboring dictionary span supplies lexical support even
                // when its low-frequency merged path lost to the split path.
                for start in [i - 1, i] {
                    let reading = candidate.term_pinyin[start..=start + 1].join(" ");
                    let term = candidate.terms[start..=start + 1].concat();
                    if term.chars().count() <= 5
                        && lexicon
                            .query_dictionary_key(&reading, 64)?
                            .iter()
                            .any(|c| c.source_role.is_trusted() && c.term == term)
                    {
                        lexical = true;
                        break;
                    }
                }
            }
            if literal || mentioned || lexical {
                eligible.push((candidate, literal || mentioned || (strong && lexical)));
            }
        }
        // Multiple supported readings are an ambiguity, not permission to pick one
        // by a second arbitrary score. Keep at most two recall slots after the winner.
        let promoted = eligible.iter().filter(|(_, promote)| *promote).count() == 1;
        eligible.sort_by_key(|(_, promote)| !*promote);
        // Recall alone must not displace an existing Top-3 whole from Top-3.
        let recall_start = if choices
            .iter()
            .take(3)
            .filter(|c| c.consumed_input_bytes == raw.len())
            .count()
            == 3
        {
            3
        } else {
            1
        };
        let mut changed = false;
        for (offset, (candidate, promote)) in eligible.into_iter().take(2).enumerate() {
            let position = if promoted && promote {
                0
            } else {
                recall_start + offset
            };
            let existing = choices.iter().position(|c| {
                c.candidate.term == candidate.term && c.consumed_input_bytes == raw.len()
            });
            if existing.is_some_and(|p| p <= position) {
                continue;
            }
            // Reconstruct and verify the original edges, never borrow the winner's score.
            let Some(path) =
                lexicon.compose_exact_path(&candidate.terms, &candidate.term_pinyin)?
            else {
                continue;
            };
            if !Evidence::valid(&path, raw) {
                continue;
            }
            if let Some(pos) = existing {
                choices.remove(pos);
            } else if choices.len() >= limit {
                if choices.last().is_none_or(|c| {
                    c.candidate.term.chars().count() != 1 || c.consumed_input_bytes >= raw.len()
                }) {
                    continue;
                }
                choices.pop();
            }
            choices.insert(
                position.min(choices.len()),
                ProductDecodeCandidate {
                    candidate: path,
                    consumed_input_bytes: raw.len(),
                },
            );
            changed = true;
        }
        Ok(changed)
    }
}

fn affirmative_phrase(context: &str, term: &str) -> bool {
    if term.chars().count() < 4 {
        return false;
    }
    let context = context
        .chars()
        .rev()
        .take(64)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<String>();
    context.match_indices(term).any(|(start, _)| {
        let left = &context[..start];
        let right = &context[start + term.len()..];
        let boundary = |c: &char| {
            matches!(
                *c,
                ',' | '，' | ';' | '；' | '.' | '。' | '!' | '！' | '?' | '？' | '\n' | '\r'
            )
        };
        left.chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric())
            && !left
                .chars()
                .rev()
                .take_while(|c| !boundary(c))
                .take(8)
                .chain(right.chars().take_while(|c| !boundary(c)).take(8))
                .any(|c| matches!(c, '不' | '没' | '未' | '非' | '别' | '勿' | '无' | '错'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_lexicon::{CandidateResolutionKind, SourceEntry};

    #[test]
    #[ignore = "requires CNIME_COMPOSITION_ASSET_TEST pointing to a fixed package asset"]
    fn packed_external_asset_preserves_every_interior_observation() {
        let path = std::env::var("CNIME_COMPOSITION_ASSET_TEST").expect("fixed asset path");
        let mut package: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let data: Data =
            serde_json::from_value(package["composition_evidence"]["interior"].take()).unwrap();
        drop(package);
        let expected = data.rows.clone();
        let words = data.words.clone();
        let totals = data.totals.clone();
        let model = Interior::from_data(data).unwrap();
        let mut count = 0;
        for (id, row) in expected.iter().enumerate() {
            for pair in row.chunks_exact(2) {
                let key = pair[0] as u16;
                assert_eq!(
                    model.support(&words[id], key >> 7, key & 127),
                    Some((u64::from(pair[1]), u64::from(totals[id])))
                );
                count += 1;
            }
        }
        println!(
            "verified_interior_words={} verified_interior_frames={count}",
            words.len()
        );
    }

    fn data() -> Data {
        Data {
            schema: "cnime-interior-evidence-v1".into(),
            words: vec!["旧".into(), "就".into(), "救".into()],
            totals: vec![1373, 150597, 2239],
            rows: vec![vec![(20 << 7) | 23, 27], vec![(20 << 7) | 23, 457], vec![]],
            minimum_count: 16,
        }
    }

    #[test]
    fn censored_counts_unknown_tags_and_invalid_assets_abstain() {
        let model = Interior::from_data(data()).unwrap();
        assert_eq!(model.support("救", 20, 23), Some((15, 2239)));
        assert!(model.gain("救", "就", 20, 23).is_none());
        assert!(model.gain("旧", "就", 20, 23).unwrap() > 2.0_f64.ln());
        assert!(model.gain("旧", "就", 19, 23).is_none());
        assert!(model.gain("旧", "未知", 20, 23).is_none());
        assert!(model.support("旧", u16::MAX, 23).is_none());
        let mut invalid = data();
        invalid.rows[0].extend([(20 << 7) | 23, 28]);
        assert!(Interior::from_data(invalid).is_err());
        let mut invalid = data();
        invalid.rows[0][1] = 15;
        assert!(Interior::from_data(invalid).is_err());
        let mut invalid = data();
        invalid.rows[0][0] = 16384;
        assert!(Interior::from_data(invalid).is_err());
        let mut invalid = data();
        invalid.rows[0].push(1);
        assert!(Interior::from_data(invalid).is_err());
    }

    #[test]
    fn contextual_mentions_do_not_treat_negation_or_embedded_substrings_as_support() {
        assert!(affirmative_phrase("用甲方旧资料补齐，", "用甲方旧资料"));
        assert!(!affirmative_phrase("不要用甲方旧资料。", "用甲方旧资料"));
        assert!(!affirmative_phrase("用甲方旧资料不行。", "用甲方旧资料"));
        assert!(!affirmative_phrase("备用甲方旧资料。", "用甲方旧资料"));
        assert!(!affirmative_phrase("甲方资料", "资料"));
        assert!(!affirmative_phrase(
            &format!("用甲方旧资料{}", "后".repeat(65)),
            "用甲方旧资料"
        ));
    }

    #[test]
    fn interior_admission_and_promotion_preserve_own_paths_and_protected_candidates() {
        let model = Interior::from_data(data()).unwrap();
        let mut syntax = super::super::super::tests::model();
        for (word, tag) in [("用", 48), ("甲方", 20), ("资料", 23)] {
            let chars = word.chars().collect::<Vec<_>>();
            for end in 1..chars.len() {
                syntax
                    .words
                    .entry(chars[..end].iter().collect())
                    .or_insert(None);
            }
            syntax.words.insert(word.into(), Some((-1.0, tag)));
        }
        let entries = [
            ("用", "yong", 1000.0),
            ("甲方", "jia fang", 1000.0),
            ("就", "jiu", 100000.0),
            ("旧", "jiu", 4000.0),
            ("救", "jiu", 3900.0),
            ("资料", "zi liao", 1000.0),
            ("旧资料", "jiu zi liao", 85.0),
        ]
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let path = |word: &str| {
            lexicon
                .compose_exact_path(
                    &["用", "甲方", word, "资料"].map(str::to_owned),
                    &["yong", "jia fang", "jiu", "zi liao"].map(str::to_owned),
                )
                .unwrap()
                .unwrap()
        };
        let base = path("就");
        let old = path("旧");
        let rescue = path("救");
        assert!(base.base_log_score() - old.base_log_score() > 2.5);
        let raw = "yongjiafangjiuziliao";
        let resolution = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            candidates: vec![base.clone(), old.clone(), rescue.clone()],
            consumed_input_bytes: raw.len(),
            correction: None,
            correction_count: 0,
            correction_cost: 0,
        };
        let original = vec![ProductDecodeCandidate {
            candidate: base.clone(),
            consumed_input_bytes: raw.len(),
        }];
        let mut choices = original.clone();
        assert!(
            model
                .recover(
                    &syntax,
                    &lexicon,
                    &mut choices,
                    &resolution,
                    &base,
                    raw,
                    "",
                    64
                )
                .unwrap()
        );
        assert_eq!(choices[0], original[0]);
        assert_eq!(choices[1].candidate, old);
        assert_eq!(choices[1].consumed_input_bytes, raw.len());
        assert!(
            model
                .recover(
                    &syntax,
                    &lexicon,
                    &mut choices,
                    &resolution,
                    &base,
                    raw,
                    "用甲方旧资料补齐，",
                    64
                )
                .unwrap()
        );
        assert_eq!(choices[0].candidate, old);
        assert_eq!(choices[1], original[0]);
        let mut negative = original.clone();
        model
            .recover(
                &syntax,
                &lexicon,
                &mut negative,
                &resolution,
                &base,
                raw,
                "不要用甲方旧资料。",
                64,
            )
            .unwrap();
        assert_eq!(negative[0], original[0]);
        let mut literal = original.clone();
        model
            .recover(
                &syntax,
                &lexicon,
                &mut literal,
                &resolution,
                &base,
                raw,
                "请照录“用甲方救资料”。",
                64,
            )
            .unwrap();
        assert_eq!(literal[0].candidate, rescue);
        let mut protected = vec![
            original[0].clone(),
            ProductDecodeCandidate {
                candidate: rescue.clone(),
                consumed_input_bytes: raw.len(),
            },
            ProductDecodeCandidate {
                candidate: old.clone(),
                consumed_input_bytes: raw.len(),
            },
        ];
        let protected_before = protected.clone();
        assert!(
            !model
                .recover(
                    &syntax,
                    &lexicon,
                    &mut protected,
                    &resolution,
                    &base,
                    raw,
                    "",
                    64
                )
                .unwrap()
        );
        assert_eq!(protected, protected_before);
        let mut full = vec![original[0].clone(); 5];
        assert!(
            !model
                .recover(&syntax, &lexicon, &mut full, &resolution, &base, raw, "", 5)
                .unwrap()
        );
        assert_eq!(full.len(), 5);
        let mut strong_data = data();
        strong_data.rows[0][1] = 900;
        let strong = Interior::from_data(strong_data).unwrap();
        let unanchored =
            Lexicon::from_bytes(ime_lexicon::encode(&entries[..entries.len() - 1]).unwrap())
                .unwrap();
        let mut unsupported = original.clone();
        assert!(
            !strong
                .recover(
                    &syntax,
                    &unanchored,
                    &mut unsupported,
                    &resolution,
                    &base,
                    raw,
                    "",
                    64
                )
                .unwrap()
        );
        assert_eq!(unsupported, original);
    }
}
