//! Bounded lexical recovery using independently observed local syntax.
use super::{ProductDecodeCandidate, QuantitySyntax, explicit_reference, interval};
use ime_lexicon::{
    Candidate, CandidateResolution, CandidateResolutionKind, CandidateScoreKind, Lexicon,
};
use serde::Deserialize;
use std::{collections::HashMap, io};

#[path = "interior_evidence.rs"]
mod interior_evidence;

#[derive(Deserialize)]
pub(super) struct Data {
    schema: String,
    source_lexicon_sha256: String,
    words: Vec<String>,
    totals: Vec<u64>,
    edges: Vec<[usize; 3]>,
    quantity_followers: HashMap<String, [u64; 2]>,
    #[serde(default)]
    interior: Option<interior_evidence::Data>,
}
pub(super) struct Evidence {
    hash: String,
    word_ids: HashMap<String, u32>,
    totals: Vec<u32>,
    offsets: Vec<u32>,
    continuations: Vec<(u32, u32)>,
    quantity_followers: HashMap<String, [u64; 2]>,
    interior: Option<interior_evidence::Interior>,
}

/// Cardinal syntax, not arbitrary runs of homophonous digits (or serial numbers).
fn cardinal(text: &str) -> bool {
    fn section(chars: &[char]) -> bool {
        let mut digit = false;
        let mut unit = 10000;
        let mut zero = false;
        for (i, c) in chars.iter().enumerate() {
            match c {
                '一' | '二' | '两' | '三' | '四' | '五' | '六' | '七' | '八' | '九' => {
                    if digit {
                        return false;
                    }
                    digit = true;
                    zero = false;
                }
                '零' | '〇' => {
                    if i == 0 || zero || digit {
                        return false;
                    }
                    zero = true;
                }
                '十' | '百' | '千' => {
                    let n = match c {
                        '十' => 10,
                        '百' => 100,
                        _ => 1000,
                    };
                    if n >= unit || (!digit && !(i == 0 && n == 10)) || zero {
                        return false;
                    }
                    unit = n;
                    digit = false;
                }
                _ => return false,
            }
        }
        !chars.is_empty() && !zero
    }
    let chars = text.chars().collect::<Vec<_>>();
    if chars.len() > 12 {
        return false;
    }
    let mut start = 0;
    let mut previous = 1_000_000_000_u64;
    for (i, c) in chars.iter().enumerate() {
        if matches!(c, '万' | '亿') {
            let unit = if *c == '亿' { 100_000_000 } else { 10_000 };
            if unit >= previous || !section(&chars[start..i]) {
                return false;
            }
            previous = unit;
            start = i + 1;
        }
    }
    (start == chars.len() && start > 0) || section(&chars[start..])
}

impl Evidence {
    pub(super) fn from_data(data: Data) -> io::Result<Self> {
        let valid_word = |w: &str| (2..=8).contains(&w.chars().count());
        if data.schema != "cnime-composition-evidence-v1"
            || data.source_lexicon_sha256.len() != 64
            || !data
                .source_lexicon_sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
            || data.words.len() > 100_000
            || data.quantity_followers.len() > 50_000
            || data.words.len() != data.totals.len()
            || data.edges.len() > 1_000_000
            || data.words.iter().any(|w| !valid_word(w))
            || data.totals.iter().any(|n| !(1..=100_000_000).contains(n))
            || data.quantity_followers.iter().any(|(w, [n, k])| {
                !valid_word(w) || !(32..=100_000_000).contains(n) || *k < 8 || k > n
            })
        {
            return Err(io::Error::other("invalid composition evidence"));
        }
        let mut word_ids = HashMap::with_capacity(data.words.len());
        for (id, word) in data.words.into_iter().enumerate() {
            if word_ids.insert(word, id as u32).is_some() {
                return Err(io::Error::other("duplicate composition word"));
            }
        }
        // Limits above make all IDs, offsets and counts exactly representable in u32.
        // Keep the on-disk schema and statistical calculations unchanged.
        let mut offsets = vec![0_u32; word_ids.len() + 1];
        for &[a, b, n] in &data.edges {
            if a >= word_ids.len() || b >= word_ids.len() || n < 2 || n as u64 > data.totals[a] {
                return Err(io::Error::other("invalid composition edge"));
            }
            offsets[a + 1] += 1;
        }
        for index in 1..offsets.len() {
            offsets[index] += offsets[index - 1];
        }
        let mut positions = offsets.clone();
        let mut continuations = vec![(0_u32, 0_u32); data.edges.len()];
        for [a, b, n] in data.edges {
            continuations[positions[a] as usize] = (b as u32, n as u32);
            positions[a] += 1;
        }
        for span in offsets.windows(2) {
            let row = &mut continuations[span[0] as usize..span[1] as usize];
            row.sort_unstable_by_key(|entry| entry.0);
            if row.windows(2).any(|pair| pair[0].0 == pair[1].0) {
                return Err(io::Error::other("duplicate composition edge"));
            }
        }
        Ok(Self {
            hash: data.source_lexicon_sha256,
            word_ids,
            totals: data.totals.into_iter().map(|n| n as u32).collect(),
            offsets,
            continuations,
            quantity_followers: data.quantity_followers,
            interior: data
                .interior
                .map(interior_evidence::Interior::from_data)
                .transpose()?,
        })
    }
    pub(super) fn validate_lexicon(&self, hash: Option<&str>) -> io::Result<()> {
        if !hash.is_some_and(|h| h.eq_ignore_ascii_case(&self.hash)) {
            eprintln!(
                "quantity_syntax.composition_evidence: lexicon sha256 mismatch (expected {}), continuing",
                self.hash
            );
        }
        Ok(())
    }
    fn next_dominates(&self, good: &str, weak: &str, next: &str) -> bool {
        let (Some(&a), Some(&b)) = (self.word_ids.get(good), self.word_ids.get(weak)) else {
            return false;
        };
        let (a_total, b_total) = (
            u64::from(self.totals[a as usize]),
            u64::from(self.totals[b as usize]),
        );
        if a_total < 16 || b_total < 16 {
            return false;
        }
        let next_id = self.word_ids.get(next).copied();
        let ak = next_id
            .and_then(|id| self.continuation_count(a, id))
            .unwrap_or(0);
        // The artifact stores counts >=2; an absent edge may have one observation.
        let bk = next_id
            .and_then(|id| self.continuation_count(b, id))
            .unwrap_or(1);
        ak >= 2 && interval(ak, a_total, 1.96).0 > 8.0 * interval(bk, b_total, 1.96).1
    }
    fn continuation_count(&self, head: u32, next: u32) -> Option<u64> {
        let row = &self.continuations
            [self.offsets[head as usize] as usize..self.offsets[head as usize + 1] as usize];
        row.binary_search_by_key(&next, |entry| entry.0)
            .ok()
            .map(|i| u64::from(row[i].1))
    }
    fn valid(c: &Candidate, raw: &str) -> bool {
        c.source_role.is_trusted()
            && c.score_kind == CandidateScoreKind::DecoderLogScore
            && c.weight.is_finite()
            && c.terms.concat() == c.term
            && c.term_pinyin.join(" ") == c.pinyin
            && c.terms.len() == c.term_pinyin.len()
            && c.terms
                .iter()
                .zip(&c.term_pinyin)
                .all(|(w, r)| w.chars().count() == r.split_ascii_whitespace().count())
            && c.pinyin.split_ascii_whitespace().collect::<String>() == raw
    }
    fn recover_quantity(
        &self,
        syntax: &QuantitySyntax,
        lexicon: &Lexicon,
        base: &Candidate,
        raw: &str,
    ) -> io::Result<Option<Candidate>> {
        let tokens = syntax.tokens(&base.term);
        if tokens.len() < 3 || tokens.len() > 12 || tokens.iter().any(|t| t.tag >= 128) {
            return Ok(None);
        }
        let syllables = base.pinyin.split_ascii_whitespace().collect::<Vec<_>>();
        let mut offsets = vec![0];
        for t in &tokens {
            offsets.push(offsets.last().unwrap() + t.text.chars().count());
        }
        if offsets.last().copied() != Some(syllables.len()) {
            return Ok(None);
        }
        for end in 1..tokens.len() {
            if !self
                .quantity_followers
                .get(&tokens[end].text)
                .is_some_and(|[n, k]| interval(*k, *n, 1.96).0 > 0.01)
            {
                continue;
            }
            // Join at most three neighboring tokens: independent tokenization can split a number.
            for start in (end.saturating_sub(3)..end).rev() {
                let Some(mut predicate) = start.checked_sub(1) else {
                    continue;
                };
                // A relative clause may end before the quantity noun phrase, and an aspect
                // particle (了/着/过) attaches to the verb before its object. Keep the
                // grammatical marker in the output and look across it only once.
                if matches!(tokens[predicate].text.as_str(), "的" | "了" | "着" | "过") {
                    let Some(previous) = predicate.checked_sub(1) else {
                        continue;
                    };
                    predicate = previous;
                }
                if !syntax.roles.verbs.contains(&tokens[predicate].tag)
                    || tokens[predicate].text.chars().count() < 2
                {
                    continue;
                }
                let n = offsets[end] - offsets[start];
                if !(2..=4).contains(&n) {
                    continue;
                }
                let original = tokens[start..end]
                    .iter()
                    .map(|t| t.text.as_str())
                    .collect::<String>();
                let reading = syllables[offsets[start]..offsets[end]].join(" ");
                let entries = lexicon.query_dictionary_key(&reading, 64)?;
                // A measure word accepts an ordinary cardinal. A bare noun requires
                // an explicit large-number unit; otherwise its classifier is missing.
                // This also keeps two valid readings (e.g. eleven / one billion before
                // a currency unit) ambiguous instead of inventing a numeric value.
                let measure =
                    [syntax.roles.classifier, syntax.roles.quantity].contains(&tokens[end].tag);
                // A counted relative-clause subject can be animate (the people
                // dismissed). General quantity affinity does not identify its verb.
                if predicate + 1 < start && measure {
                    continue;
                }
                let amounts = entries
                    .iter()
                    .filter(|c| {
                        c.source_role.is_trusted()
                            && c.term.chars().count() == n
                            && cardinal(&c.term)
                            && (measure || c.term.ends_with(['万', '亿']))
                    })
                    .collect::<Vec<_>>();
                // Ambiguous numeric readings are not resolved by frequency alone.
                let [amount] = amounts.as_slice() else {
                    continue;
                };
                if cardinal(&original) && original != amount.term {
                    continue;
                }
                let mut terms = tokens[..start]
                    .iter()
                    .map(|t| t.text.clone())
                    .collect::<Vec<_>>();
                terms.push(amount.term.clone());
                terms.extend(tokens[end..].iter().map(|t| t.text.clone()));
                let mut readings = (0..start)
                    .map(|i| syllables[offsets[i]..offsets[i + 1]].join(" "))
                    .collect::<Vec<_>>();
                readings.push(reading);
                readings.extend(
                    (end..tokens.len()).map(|i| syllables[offsets[i]..offsets[i + 1]].join(" ")),
                );
                let mut verb_changed = false;
                {
                    let verbs = lexicon.query_dictionary_key(&readings[predicate], 64)?;
                    let alternatives = verbs
                        .iter()
                        .filter(|c| {
                            c.source_role.is_trusted()
                                && syntax
                                    .words
                                    .get(&c.term)
                                    .and_then(|x| *x)
                                    .is_some_and(|(_, tag)| syntax.roles.verbs.contains(&tag))
                                && syntax
                                    .quantity_support_dominates(&tokens[predicate].text, &c.term)
                        })
                        .collect::<Vec<_>>();
                    if let [verb] = alternatives.as_slice() {
                        terms[predicate] = verb.term.clone();
                        verb_changed = true;
                    }
                }
                if original == amount.term && !verb_changed {
                    continue;
                }
                if !verb_changed
                    && !syntax
                        .profiles
                        .get(&tokens[predicate].text)
                        .is_some_and(|[n, k]| *n >= 32 && *k >= 3)
                {
                    continue;
                }
                if let Some(candidate) = lexicon.compose_exact_path(&terms, &readings)?
                    && Self::valid(&candidate, raw)
                {
                    return Ok(Some(candidate));
                }
            }
        }
        Ok(None)
    }
    /// Remove a whole only after its independently reconstructed replacement is
    /// actually selectable. Prefixes, quotations and unresolved ambiguity survive.
    pub(super) fn rejected_quantities(
        &self,
        syntax: &QuantitySyntax,
        lexicon: &Lexicon,
        choices: &[ProductDecodeCandidate],
        raw: &str,
        context: &str,
    ) -> io::Result<Vec<String>> {
        let mut rejected = Vec::new();
        for choice in choices
            .iter()
            .filter(|c| c.consumed_input_bytes == raw.len())
        {
            let base = &choice.candidate;
            if !Self::valid(base, raw) || explicit_reference(context, &base.term) {
                continue;
            }
            if let Some(replacement) = self.recover_quantity(syntax, lexicon, base, raw)?
                && replacement.term != base.term
                && choices.iter().any(|c| {
                    c.consumed_input_bytes == raw.len() && c.candidate.term == replacement.term
                })
            {
                rejected.push(base.term.clone());
            }
        }
        Ok(rejected)
    }
    pub(super) fn recover(
        &self,
        syntax: &QuantitySyntax,
        lexicon: &Lexicon,
        choices: &mut Vec<ProductDecodeCandidate>,
        resolution: &CandidateResolution,
        raw: &str,
        context: &str,
        limit: usize,
    ) -> io::Result<bool> {
        if resolution.kind != CandidateResolutionKind::Decoded
            || resolution.correction_count != 0
            || resolution.correction_cost != 0
            || resolution.correction.is_some()
            || resolution.consumed_input_bytes != raw.len()
        {
            return Ok(false);
        }
        let Some(base) = choices
            .first()
            .filter(|c| c.consumed_input_bytes == raw.len())
            .map(|c| c.candidate.clone())
        else {
            return Ok(false);
        };
        if !Self::valid(&base, raw) || explicit_reference(context, &base.term) {
            return Ok(false);
        }
        if let Some(interior) = &self.interior
            && interior.recover(
                syntax, lexicon, choices, resolution, &base, raw, context, limit,
            )?
        {
            return Ok(true);
        }
        let mut selected = self.recover_quantity(syntax, lexicon, &base, raw)?;
        if selected.is_none()
            && base.terms.len() == 2
            && base.term.chars().count() <= 12
            && base
                .term_pinyin
                .iter()
                .all(|r| r.split_ascii_whitespace().count() >= 2)
        {
            let tail = syntax.tokens(&base.terms[1]);
            if let Some(next) = tail.first().filter(|t| t.text.chars().count() >= 2) {
                for c in resolution.candidates.iter().take(64) {
                    if !Self::valid(c, raw)
                        || c.term_pinyin != base.term_pinyin
                        || c.terms.len() != 2
                        || c.terms[1] != base.terms[1]
                        || c.terms[0] == base.terms[0]
                        || base.base_log_score() - c.base_log_score() > 5.0
                    {
                        continue;
                    }
                    if self.next_dominates(&c.terms[0], &base.terms[0], &next.text) {
                        // Require independent head membership and preserve this exact path's score.
                        if let Some(path) = lexicon.compose_exact_path(&c.terms, &c.term_pinyin)? {
                            if selected.as_ref().is_some_and(|old| old.term != path.term) {
                                return Ok(false);
                            }
                            selected = Some(path);
                        }
                    }
                }
            }
        }
        let Some(selected) = selected else {
            return Ok(false);
        };
        if selected.term == base.term || limit < 5 {
            return Ok(false);
        }
        let existing = choices
            .iter()
            .position(|c| c.candidate.term == selected.term && c.consumed_input_bytes == raw.len());
        if let Some(pos) = existing {
            choices.remove(pos);
        } else if choices.len() >= limit {
            if choices.last().is_none_or(|c| {
                c.candidate.term.chars().count() != 1 || c.consumed_input_bytes >= raw.len()
            }) {
                return Ok(false);
            }
            choices.pop();
        }
        choices.insert(
            0,
            ProductDecodeCandidate {
                candidate: selected,
                consumed_input_bytes: raw.len(),
            },
        );
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires CNIME_COMPOSITION_ASSET_TEST pointing to a fixed package asset"]
    fn compact_external_asset_preserves_all_stored_counts() {
        let path = std::env::var("CNIME_COMPOSITION_ASSET_TEST").expect("fixed asset path");
        let mut package: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let data: Data = serde_json::from_value(package["composition_evidence"].take()).unwrap();
        drop(package);
        let expected = data.edges.clone();
        let totals = data.totals.clone();
        let model = Evidence::from_data(data).unwrap();
        for (id, total) in totals.iter().enumerate() {
            assert_eq!(u64::from(model.totals[id]), *total);
        }
        for &[a, b, n] in &expected {
            assert_eq!(model.continuation_count(a as u32, b as u32), Some(n as u64));
        }
        println!(
            "verified_words={} verified_edges={}",
            totals.len(),
            expected.len()
        );
    }
    #[test]
    fn compact_rows_keep_missing_values_and_validate_duplicates_and_ranges() {
        let data = || Data {
            schema: "cnime-composition-evidence-v1".into(),
            source_lexicon_sha256: "A".repeat(64),
            words: vec!["甲地".into(), "乙地".into(), "丙地".into()],
            totals: vec![100, 100, 100],
            edges: vec![[2, 0, 19], [0, 2, 31], [0, 1, 7]],
            quantity_followers: HashMap::new(),
            interior: None,
        };
        let model = Evidence::from_data(data()).unwrap();
        assert_eq!(model.continuation_count(0, 1), Some(7));
        assert_eq!(model.continuation_count(0, 2), Some(31));
        assert_eq!(model.continuation_count(2, 0), Some(19));
        assert_eq!(model.continuation_count(1, 0), None);
        assert_eq!(model.continuation_count(0, 0), None);
        let mut duplicate = data();
        duplicate.edges.push([0, 1, 8]);
        assert!(Evidence::from_data(duplicate).is_err());
        let mut invalid = data();
        invalid.edges.push([0, 3, 2]);
        assert!(Evidence::from_data(invalid).is_err());
        let mut oversized = data();
        oversized.totals[0] = u64::from(u32::MAX) + 1;
        assert!(Evidence::from_data(oversized).is_err());
    }
    fn evidence() -> Evidence {
        Evidence::from_data(Data {
            schema: "cnime-composition-evidence-v1".into(),
            source_lexicon_sha256: "A".repeat(64),
            words: vec!["甲地".into(), "甲弟".into(), "机场".into()],
            totals: vec![100, 10000, 1000],
            edges: vec![[0, 2, 30], [1, 2, 2]],
            quantity_followers: HashMap::from([("人民币".into(), [1000, 100])]),
            interior: None,
        })
        .unwrap()
    }
    #[test]
    fn continuation_evidence_abstains_on_unknown_sparse_and_reversed_pairs() {
        let model = evidence();
        assert!(model.next_dominates("甲地", "甲弟", "机场"));
        assert!(!model.next_dominates("甲弟", "甲地", "机场"));
        assert!(!model.next_dominates("甲地", "甲弟", "未知"));
        assert!(!model.next_dominates("不存在", "甲弟", "机场"));
        assert!(model.validate_lexicon(Some(&"A".repeat(64))).is_ok());
        assert!(model.validate_lexicon(Some(&"B".repeat(64))).is_ok());
        assert!(model.validate_lexicon(None).is_ok());
    }
    #[test]
    fn money_recovery_reopens_fused_head_and_keeps_old_paths_and_literal_reference() {
        let mut syntax = super::super::tests::model();
        syntax.default_score = -20.0;
        syntax.profiles.insert("开除".into(), [1000, 2]);
        syntax.profiles.insert("开出".into(), [100, 30]);
        let words = [
            ("被", 5),
            ("开除", 2),
            ("开出", 2),
            ("一一", 3),
            ("一亿", 3),
            ("二十", 3),
            ("个", 4),
            ("人", 5),
            ("人民币", 5),
            ("的", 5),
            ("了", 5),
            ("账单", 5),
        ];
        for (word, tag) in words {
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
            ("被", "bei"),
            ("被开除", "bei kai chu"),
            ("开除", "kai chu"),
            ("开出", "kai chu"),
            ("一一", "yi yi"),
            ("一亿", "yi yi"),
            ("二十", "er shi"),
            ("个", "ge"),
            ("人", "ren"),
            ("人民币", "ren min bi"),
            ("的", "de"),
            ("了", "le"),
            ("账单", "zhang dan"),
        ]
        .map(|(term, pinyin)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight: 1000.0,
        });
        let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let base = lexicon
            .compose_exact_path(
                &["被开除", "一一", "人民币", "的", "账单"].map(str::to_owned),
                &["bei kai chu", "yi yi", "ren min bi", "de", "zhang dan"].map(str::to_owned),
            )
            .unwrap()
            .unwrap();
        let raw = "beikaichuyiyirenminbidezhangdan";
        let resolution = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            candidates: vec![base.clone()],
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
            evidence()
                .recover(&syntax, &lexicon, &mut choices, &resolution, raw, "", 64)
                .unwrap()
        );
        assert_eq!(choices[0].candidate.term, "被开出一亿人民币的账单");
        assert_eq!(
            choices[0].candidate.terms,
            ["被", "开出", "一亿", "人民币", "的", "账单"]
        );
        assert_eq!(choices[0].consumed_input_bytes, raw.len());
        assert_eq!(choices[1], original[0]);
        assert_eq!(
            evidence()
                .rejected_quantities(&syntax, &lexicon, &choices, raw, "")
                .unwrap(),
            [base.term.clone()]
        );
        assert!(
            evidence()
                .rejected_quantities(&syntax, &lexicon, &original, raw, "")
                .unwrap()
                .is_empty()
        );
        // Moving the marker across the amount must preserve it and reopen the
        // predicate before the relative-clause boundary, not the marker itself.
        let relative = lexicon
            .compose_exact_path(
                &["被开除", "的", "一一", "人民币", "账单"].map(str::to_owned),
                &["bei kai chu", "de", "yi yi", "ren min bi", "zhang dan"].map(str::to_owned),
            )
            .unwrap()
            .unwrap();
        let relative_raw = "beikaichudeyiyirenminbizhangdan";
        let mut relative_resolution = resolution.clone();
        relative_resolution.candidates = vec![relative.clone()];
        relative_resolution.consumed_input_bytes = relative_raw.len();
        let mut relative_choices = vec![ProductDecodeCandidate {
            candidate: relative,
            consumed_input_bytes: relative_raw.len(),
        }];
        assert!(
            evidence()
                .recover(
                    &syntax,
                    &lexicon,
                    &mut relative_choices,
                    &relative_resolution,
                    relative_raw,
                    "",
                    64
                )
                .unwrap()
        );
        assert_eq!(relative_choices[0].candidate.term, "被开出的一亿人民币账单");
        assert_eq!(
            relative_choices[0].candidate.terms,
            ["被", "开出", "的", "一亿", "人民币", "账单"]
        );
        assert_eq!(
            evidence()
                .rejected_quantities(&syntax, &lexicon, &relative_choices, relative_raw, "")
                .unwrap(),
            ["被开除的一一人民币账单"]
        );
        assert!(
            evidence()
                .rejected_quantities(
                    &syntax,
                    &lexicon,
                    &relative_choices,
                    relative_raw,
                    "请照录“被开除的一一人民币账单”。"
                )
                .unwrap()
                .is_empty()
        );
        // An aspect particle after the verb is crossed the same way (了/着/过 attach to the
        // verb before its object) and stays in the output.
        let aspect = lexicon
            .compose_exact_path(
                &["被开除", "了", "一一", "人民币", "的", "账单"].map(str::to_owned),
                &[
                    "bei kai chu",
                    "le",
                    "yi yi",
                    "ren min bi",
                    "de",
                    "zhang dan",
                ]
                .map(str::to_owned),
            )
            .unwrap()
            .unwrap();
        let aspect_raw = "beikaichuleyiyirenminbidezhangdan";
        let mut aspect_resolution = resolution.clone();
        aspect_resolution.candidates = vec![aspect.clone()];
        aspect_resolution.consumed_input_bytes = aspect_raw.len();
        let mut aspect_choices = vec![ProductDecodeCandidate {
            candidate: aspect,
            consumed_input_bytes: aspect_raw.len(),
        }];
        assert!(
            evidence()
                .recover(
                    &syntax,
                    &lexicon,
                    &mut aspect_choices,
                    &aspect_resolution,
                    aspect_raw,
                    "",
                    64
                )
                .unwrap()
        );
        assert_eq!(
            aspect_choices[0].candidate.terms,
            ["被", "开出", "了", "一亿", "人民币", "的", "账单"]
        );
        let mut literal = original.clone();
        let people = lexicon
            .compose_exact_path(
                &["被开除", "的", "二十", "个", "人"].map(str::to_owned),
                &["bei kai chu", "de", "er shi", "ge", "ren"].map(str::to_owned),
            )
            .unwrap()
            .unwrap();
        let mut measure_evidence = evidence();
        measure_evidence
            .quantity_followers
            .insert("个".into(), [1000, 100]);
        assert!(
            measure_evidence
                .recover_quantity(&syntax, &lexicon, &people, "beikaichudeershigeren")
                .unwrap()
                .is_none()
        );
        // Counted people after the aspect particle keep their verb as well.
        let dismissed = lexicon
            .compose_exact_path(
                &["被开除", "了", "二十", "个", "人"].map(str::to_owned),
                &["bei kai chu", "le", "er shi", "ge", "ren"].map(str::to_owned),
            )
            .unwrap()
            .unwrap();
        assert!(
            measure_evidence
                .recover_quantity(&syntax, &lexicon, &dismissed, "beikaichuleershigeren")
                .unwrap()
                .is_none()
        );
        assert!(
            !evidence()
                .recover(
                    &syntax,
                    &lexicon,
                    &mut literal,
                    &resolution,
                    raw,
                    "请照录“被开除一一人民币的账单”。",
                    64
                )
                .unwrap()
        );
        assert_eq!(literal, original);
        let mut corrected = resolution.clone();
        corrected.correction_count = 1;
        assert!(
            !evidence()
                .recover(&syntax, &lexicon, &mut literal, &corrected, raw, "", 64)
                .unwrap()
        );
    }
    #[test]
    fn numeric_grammar_does_not_confuse_distributive_or_serial_digits_with_amounts() {
        for s in [
            "一亿",
            "十亿",
            "三百",
            "两万",
            "一百零五",
            "九千八百七十六",
            "一亿三千万",
        ] {
            assert!(cardinal(s), "{s}");
        }
        for s in [
            "一一",
            "意义",
            "一二三",
            "亿",
            "一十百",
            "百一",
            "一万万",
            "一亿亿",
            "一百零",
        ] {
            assert!(!cardinal(s), "{s}");
        }
    }
}
