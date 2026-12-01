//! Formal primary decisions over original paths, before surface projection.
//! Word-conditioned tag probabilities are learned from independent corpus sentences.
use super::{ProductDecodeCandidate, QuantitySyntax, Token, explicit_reference, interval};
use crate::candidate_path::exact_primary_paths;
use ime_lexicon::{Candidate, CandidateResolution, CandidateResolutionKind, Lexicon};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    io,
};

#[derive(Deserialize)]
pub(super) struct Data {
    schema: String,
    source_lexicon_sha256: String,
    words: Vec<String>,
    totals: Vec<u32>,
    rows: Vec<Vec<u32>>,
    left_totals: Vec<u32>,
    left_rows: Vec<Vec<u32>>,
    #[serde(default)]
    starts: Vec<u32>,
    #[serde(default)]
    occurrences: Vec<u32>,
    tag_counts: Vec<u32>,
    bigrams: Vec<[u32; 2]>,
    trigrams: Vec<[u32; 2]>,
}

pub(super) struct PathSequence {
    hash: String,
    ids: HashMap<String, usize>,
    totals: Vec<u32>,
    rows: Vec<Vec<(u16, u32)>>,
    left_totals: Vec<u32>,
    left_rows: Vec<Vec<(u16, u32)>>,
    starts: Vec<u32>,
    occurrences: Vec<u32>,
    prior: Vec<f64>,
    bigrams: HashMap<u32, u32>,
    trigrams: HashMap<u32, u32>,
}

#[derive(Clone)]
struct Feature {
    word: String,
    tag: u16,
    contextual: bool,
}

impl PathSequence {
    pub(super) fn from_data(data: Data) -> io::Result<Self> {
        let invalid = || io::Error::other("invalid path sequence evidence");
        if data.schema != "cnime-path-sequence-v1"
            || data.source_lexicon_sha256.len() != 64
            || !data
                .source_lexicon_sha256
                .bytes()
                .all(|c| c.is_ascii_hexdigit())
            || data.words.len() > 100_000
            || data.words.len() != data.rows.len()
            || data.words.len() != data.totals.len()
            || data.tag_counts.len() != 128
            || data.words.len() != data.left_totals.len()
            || data.words.len() != data.left_rows.len()
            || (!data.starts.is_empty() && data.starts.len() != data.words.len())
            || data.starts.len() != data.occurrences.len()
            || data
                .starts
                .iter()
                .zip(&data.occurrences)
                .any(|(k, n)| k > n || *n > 100_000_000)
            || data
                .words
                .iter()
                .any(|w| !(1..=8).contains(&w.chars().count()))
            || data.totals.iter().any(|n| !(32..=100_000_000).contains(n))
            || data.rows.iter().map(Vec::len).sum::<usize>() > 4_000_000
            || data.left_rows.iter().map(Vec::len).sum::<usize>() > 4_000_000
            || data.left_totals.iter().any(|n| *n > 100_000_000)
            || data.bigrams.len() > 16_384
            || data.trigrams.len() > 2_097_152
        {
            return Err(invalid());
        }
        let total = data.tag_counts.iter().map(|&n| u64::from(n)).sum::<u64>();
        if total == 0 {
            return Err(invalid());
        }
        let prior = data
            .tag_counts
            .iter()
            .map(|&n| (f64::from(n) + 0.5) / (total as f64 + 64.0))
            .collect();
        let mut ids = HashMap::new();
        for (id, w) in data.words.into_iter().enumerate() {
            if ids.insert(w, id).is_some() {
                return Err(invalid());
            }
        }
        let mut rows = Vec::with_capacity(ids.len());
        for (id, raw) in data.rows.into_iter().enumerate() {
            if raw.len() % 2 != 0 {
                return Err(invalid());
            }
            let mut row = Vec::new();
            let mut sum = 0_u64;
            for pair in raw.chunks_exact(2) {
                if pair[0] >= 128 || pair[1] < 2 || pair[1] > data.totals[id] {
                    return Err(invalid());
                }
                row.push((pair[0] as u16, pair[1]));
                sum += u64::from(pair[1]);
            }
            row.sort_unstable_by_key(|p| p.0);
            if sum > u64::from(data.totals[id]) || row.windows(2).any(|p| p[0].0 == p[1].0) {
                return Err(invalid());
            }
            rows.push(row);
        }
        let mut left_rows = Vec::with_capacity(ids.len());
        for (id, raw) in data.left_rows.into_iter().enumerate() {
            if raw.len() % 2 != 0 {
                return Err(invalid());
            }
            let mut row = Vec::new();
            let mut sum = 0_u64;
            for pair in raw.chunks_exact(2) {
                if pair[0] >= 128 || pair[1] < 2 || pair[1] > data.left_totals[id] {
                    return Err(invalid());
                }
                row.push((pair[0] as u16, pair[1]));
                sum += u64::from(pair[1]);
            }
            row.sort_unstable_by_key(|p| p.0);
            if sum > u64::from(data.left_totals[id]) || row.windows(2).any(|p| p[0].0 == p[1].0) {
                return Err(invalid());
            }
            left_rows.push(row);
        }
        let table = |pairs: Vec<[u32; 2]>, bound: u32| -> io::Result<HashMap<u32, u32>> {
            let mut result = HashMap::new();
            for [key, n] in pairs {
                if key >= bound || n == 0 || n > 100_000_000 || result.insert(key, n).is_some() {
                    return Err(invalid());
                }
            }
            Ok(result)
        };
        let bigrams = table(data.bigrams, 16_384)?;
        let trigrams = table(data.trigrams, 2_097_152)?;
        if bigrams.iter().any(|(&key, &n)| {
            n > data.tag_counts[(key / 128) as usize] || n > data.tag_counts[(key % 128) as usize]
        }) || trigrams.iter().any(|(&key, &n)| {
            n > *bigrams.get(&(key / 128)).unwrap_or(&0)
                || n > *bigrams.get(&(key % 16384)).unwrap_or(&0)
        }) {
            return Err(invalid());
        }
        Ok(Self {
            hash: data.source_lexicon_sha256,
            ids,
            totals: data.totals,
            rows,
            prior,
            left_totals: data.left_totals,
            left_rows,
            starts: data.starts,
            occurrences: data.occurrences,
            bigrams,
            trigrams,
        })
    }
    pub(super) fn validate_lexicon(&self, hash: Option<&str>) -> io::Result<()> {
        if !hash.is_some_and(|h| h.eq_ignore_ascii_case(&self.hash)) {
            eprintln!(
                "quantity_syntax.path_sequence: lexicon sha256 mismatch (expected {}), continuing",
                self.hash
            );
        }
        Ok(())
    }
    fn bounds(&self, word: &str, tag: u16) -> Option<(f64, f64)> {
        let &id = self.ids.get(word)?;
        if tag >= 128 {
            return None;
        }
        let observed = self.rows[id]
            .binary_search_by_key(&tag, |p| p.0)
            .ok()
            .map(|i| self.rows[id][i].1);
        // The file omits counts below two: absence means zero OR one. It is
        // uncertainty for a rejected reading, never positive support for a new one.
        let n = u64::from(self.totals[id]);
        let low = observed.map_or(0.0, |k| interval(u64::from(k), n, 1.96).0);
        let high = interval(u64::from(observed.unwrap_or(1)), n, 1.96).1;
        let chance = self.prior[usize::from(tag)];
        Some((
            if low == 0.0 {
                f64::NEG_INFINITY
            } else {
                (low / chance).ln()
            },
            (high.max(1e-12) / chance).ln(),
        ))
    }
    fn features(tokens: &[Token], context: Option<&Token>) -> Vec<Feature> {
        let mut result = tokens
            .windows(2)
            .map(|p| Feature {
                word: p[0].text.clone(),
                tag: p[1].tag,
                contextual: false,
            })
            .collect::<Vec<_>>();
        if let (Some(left), Some(right)) = (context, tokens.first()) {
            result.push(Feature {
                word: left.text.clone(),
                tag: right.tag,
                contextual: true,
            });
        }
        result
    }
    fn contrast(
        &self,
        good: &[Token],
        base: &[Token],
        context: Option<&Token>,
    ) -> Option<(f64, f64)> {
        let mut good = Self::features(good, context);
        let mut base = Self::features(base, context);
        // Cancel shared observations before comparing uncertainty, not afterwards.
        good.retain(|a| {
            if let Some(i) = base
                .iter()
                .position(|b| a.word == b.word && a.tag == b.tag && a.contextual == b.contextual)
            {
                base.remove(i);
                false
            } else {
                true
            }
        });
        if good.is_empty() && base.is_empty() {
            return None;
        }
        if good.len() + base.len() > 8 {
            return None;
        }
        let (mut gain, mut context_gain) = (0.0, 0.0);
        for f in good {
            let (lo, _) = self.bounds(&f.word, f.tag)?;
            gain += lo;
            if f.contextual {
                context_gain += lo;
            }
        }
        for f in base {
            let (_, hi) = self.bounds(&f.word, f.tag)?;
            gain -= hi;
            if f.contextual {
                context_gain -= hi;
            }
        }
        Some((gain, context_gain))
    }
    fn continuation_guard(&self, context: &[Token], good: u16, base: u16) -> Option<f64> {
        if context.len() < 2 || good >= 128 || base >= 128 {
            return None;
        }
        let pair = &context[context.len() - 2..];
        if pair.iter().any(|t| t.tag >= 128) {
            return None;
        }
        let key = u32::from(pair[0].tag) * 128 + u32::from(pair[1].tag);
        let n = u64::from(*self.bigrams.get(&key)?);
        if n < 64 {
            return None;
        }
        let a = u64::from(
            *self
                .trigrams
                .get(&(key * 128 + u32::from(good)))
                .unwrap_or(&0),
        );
        let b = u64::from(
            *self
                .trigrams
                .get(&(key * 128 + u32::from(base)))
                .unwrap_or(&0),
        );
        if a < 8 {
            return None;
        }
        let lo = interval(a, n, 1.96).0 / self.prior[usize::from(good)];
        let hi = interval(b, n, 1.96).1 / self.prior[usize::from(base)];
        Some((lo.max(1e-12) / hi.max(1e-12)).ln())
    }
    fn left_guard(&self, good: &str, base: &str, previous: u16) -> Option<f64> {
        let bound = |word: &str| {
            let &id = self.ids.get(word)?;
            let n = u64::from(self.left_totals[id]);
            if n < 32 || previous >= 128 {
                return None;
            }
            let observed = self.left_rows[id]
                .binary_search_by_key(&previous, |p| p.0)
                .ok()
                .map(|i| self.left_rows[id][i].1);
            let low = observed.map_or(0.0, |k| interval(u64::from(k), n, 1.96).0);
            let high = interval(u64::from(observed.unwrap_or(1)), n, 1.96).1;
            Some(((low, high), observed.unwrap_or(0)))
        };
        let ((_, good_high), support) = bound(good)?;
        if support < 8 {
            return None;
        }
        let ((base_low, _), _) = bound(base)?;
        // Compatibility guard, not a second independent bonus: a lexical left
        // neighbor must be observed and must not be confidently worse than the base.
        Some((good_high.max(1e-12) / base_low.max(1e-12)).ln())
    }
    pub(super) fn decide(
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
            || limit < 5
        {
            return Ok(false);
        }
        let Some(shown) = choices
            .first()
            .filter(|c| c.consumed_input_bytes == raw.len())
        else {
            return Ok(false);
        };
        if explicit_reference(context, &shown.candidate.term) {
            return Ok(false);
        }
        let paths = exact_primary_paths(raw, &resolution.candidates);
        // Earlier validated syntax decisions remain authoritative during migration.
        // A literal reference may still override them through the same admission path.
        let may_promote = resolution.candidates.first().is_some_and(|c| {
            c.stable_id == shown.candidate.stable_id && c.term == shown.candidate.term
        });
        let Some(base) = paths.iter().copied().find(|p| {
            p.term == shown.candidate.term && p.term_pinyin == shown.candidate.term_pinyin
        }) else {
            return Ok(false);
        };
        let base_tokens = syntax.tokens(&base.term);
        if base_tokens.len() < 2
            || base_tokens.len() > 12
            || base_tokens.iter().any(|t| t.tag >= 128)
        {
            return Ok(false);
        }
        let context_text = context
            .chars()
            .rev()
            .take(64)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<String>();
        let context_tokens =
            syntax.tokens(context_text.trim_end_matches(|c: char| !c.is_alphanumeric()));
        let previous = context_tokens.last().filter(|t| t.tag < 128);
        let mut analyses = HashMap::<String, Option<(f64, f64, bool)>>::new();
        // All paths below use the same reading; reuse span lookups only in this request.
        let mut span_words = HashMap::<(usize, usize), HashSet<String>>::new();
        let mut accepted = Vec::<(Candidate, f64, bool)>::new();
        for candidate in paths.iter().copied() {
            if candidate.term == base.term || candidate.pinyin != base.pinyin {
                continue;
            }
            let gap = base.base_log_score() - candidate.base_log_score();
            if gap > 5.0 {
                continue;
            }
            let literal = explicit_reference(context, &candidate.term);
            let analysis = analyses.entry(candidate.term.clone()).or_insert_with(|| {
                let tokens = syntax.tokens(&candidate.term);
                if tokens.len() < 2
                    || tokens.len() > 12
                    || tokens.iter().any(|t| t.tag >= 128)
                    || !local_alternative(base, candidate, &base_tokens, &tokens)
                {
                    return None;
                }
                if !literal
                    && context.trim().is_empty()
                    && self
                        .initial_support(&tokens[0].text)
                        .is_none_or(|(k, _)| k < 2)
                {
                    return None;
                }
                let empty = self.contrast(&tokens, &base_tokens, None);
                let contextual = self.contrast(&tokens, &base_tokens, previous);
                let (mut gain, context_gain) =
                    contextual.or(empty).or(literal.then_some((0.0, 0.0)))?;
                let affinity = |tokens: &[Token]| {
                    syntax.word_associations.as_ref().map_or(0.0_f64, |model| {
                        context_tokens
                            .iter()
                            .filter(|t| t.text.chars().count() >= 2)
                            .flat_map(|left| {
                                tokens.iter().filter(|t| t.text.chars().count() >= 2).map(
                                    move |right| f64::from(model.bonus(&left.text, &right.text)),
                                )
                            })
                            .fold(0.0_f64, f64::max)
                    })
                };
                gain += affinity(&tokens) - affinity(&base_tokens);
                let supported_context = context_gain > 0.0
                    && self
                        .continuation_guard(&context_tokens, tokens[0].tag, base_tokens[0].tag)
                        .is_some_and(|g| g > 0.0)
                    && previous
                        .and_then(|p| self.left_guard(&tokens[0].text, &base_tokens[0].text, p.tag))
                        .is_some_and(|g| g > 0.0);
                Some((
                    gain,
                    empty.map_or(f64::NEG_INFINITY, |(g, _)| g),
                    supported_context,
                ))
            });
            let Some((gain, empty_gain, supported_context)) = *analysis else {
                continue;
            };
            if !literal && gain < 2_f64.ln() {
                continue;
            }
            // Validate every boundary path BEFORE reducing to a display surface. A weak
            // dictionary edge in a high-scoring path must not hide a valid alternative.
            // Reject unsupported spans before the more expensive full path reconstruction.
            if !literal
                && !changed_span_has_lexical_support(lexicon, base, candidate, &mut span_words)?
            {
                continue;
            }
            let Some(verified) =
                lexicon.compose_exact_path(&candidate.terms, &candidate.term_pinyin)?
            else {
                continue;
            };
            let gap = base.base_log_score() - verified.base_log_score();
            if gap > 5.0 {
                continue;
            }
            // Recency by itself cannot promote. Require independently supported local syntax.
            let promote = literal
                || (may_promote
                    && empty_gain > 0.0
                    && ((previous.is_some() && supported_context && gain - gap.max(0.0) > 0.0)
                        || (context.trim().is_empty()
                            && self.predicate_over_fragment(
                                syntax,
                                &syntax.tokens(&candidate.term),
                                &base_tokens,
                            ))));
            // On a context-free short input whose first already covers every syllable with multi-
            // syllable words (建好|仓库), do not insert a non-promoting fragmented split (渐|好|仓库)
            // onto the first page as syntax evidence (docs/163).
            if !promote
                && !literal
                && context.trim().is_empty()
                && !crate::alternative_window::SINGLE_SENTENCE_STAGE1_OFF
                    .load(std::sync::atomic::Ordering::Relaxed)
                && base.lexical_coverage.total_syllables <= 6
                && base.lexical_coverage.covered_syllables == base.lexical_coverage.total_syllables
                && verified.lexical_coverage.covered_syllables
                    < base.lexical_coverage.total_syllables
            {
                continue;
            }
            let decision = (verified, gain - gap.max(0.0), promote);
            if std::env::var_os("CNIME_TRACE_DECODE").as_deref() == Some(std::ffi::OsStr::new("1"))
            {
                println!(
                    "trace=path_decision raw={raw} candidate={} terms={} gain={gain:.6} empty_gain={empty_gain:.6} gap={gap:.6} context_guard={supported_context} promote={promote}",
                    candidate.term,
                    candidate.terms.join("|")
                );
            }
            // Only now merge surface rows. The winning path keeps its own score/identity.
            if let Some(old) = accepted
                .iter_mut()
                .find(|(p, _, _)| p.term == candidate.term)
            {
                if decision.2 > old.2 || (decision.2 == old.2 && decision.1 > old.1) {
                    *old = decision;
                }
            } else {
                accepted.push(decision);
            }
        }
        accepted.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.total_cmp(&a.1)));
        let unique = accepted.iter().filter(|x| x.2).count() == 1;
        let complete_count = choices
            .iter()
            .filter(|c| c.consumed_input_bytes == raw.len())
            .count();
        let mut recall_slots = 3_usize.saturating_sub(complete_count);
        let recall_start = choices
            .iter()
            .take(3)
            .enumerate()
            .filter(|(_, c)| c.consumed_input_bytes == raw.len())
            .map(|(i, _)| i + 1)
            .max()
            .unwrap_or(1);
        let mut changed = false;
        let mut inserted = 0;
        for (candidate, _, promote) in accepted {
            if inserted == 2 {
                break;
            }
            let pos = if unique && promote {
                0
            } else {
                recall_start + inserted
            };
            let existing = choices.iter().position(|c| {
                c.candidate.term == candidate.term && c.consumed_input_bytes == raw.len()
            });
            if existing.is_none() && !(unique && promote) {
                if recall_slots == 0 {
                    continue;
                }
                recall_slots -= 1;
            }
            if existing.is_some_and(|i| i <= pos) {
                continue;
            }
            if let Some(i) = existing {
                choices.remove(i);
            } else if choices.len() >= limit {
                if choices.last().is_none_or(|c| {
                    c.candidate.term.chars().count() != 1 || c.consumed_input_bytes >= raw.len()
                }) {
                    continue;
                }
                choices.pop();
            }
            choices.insert(
                pos.min(choices.len()),
                ProductDecodeCandidate {
                    candidate,
                    consumed_input_bytes: raw.len(),
                },
            );
            inserted += 1;
            changed = true;
        }
        Ok(changed)
    }

    fn initial_support(&self, word: &str) -> Option<(u32, u32)> {
        let id = *self.ids.get(word)?;
        Some((*self.starts.get(id)?, *self.occurrences.get(id)?))
    }

    /// Whether `pieces` opens a context-free input with a one-character bound morpheme that almost
    /// never starts a sentence in corpus text (docs/163: 间 in 间|好|仓库 has 26/5284 = 0.49%).
    pub(super) fn starts_stranded(&self, pieces: &[String], has_context: bool) -> bool {
        if has_context || pieces.len() < 2 {
            return false;
        }
        let mut chars = pieces[0].chars();
        let (Some(only), None) = (chars.next(), chars.next()) else {
            return false;
        };
        if !crate::bound_characters::is_bound(only) {
            return false;
        }
        match self.initial_support(&pieces[0]) {
            None => true,
            Some((starts, occurrences)) => {
                starts < 2
                    || (occurrences >= 128
                        && f64::from(starts) < 0.006 * f64::from(occurrences))
            }
        }
    }

    /// Whether `pieces` has three or more terms including an adjacent pair of single characters
    /// and every adjacent word-to-tag transition lies below random tag chance even at its 95%
    /// Wilson upper bound (docs/163: 间|好|仓库, 见|好|仓库, 剪|好|仓库, 尽力|白|开).
    pub(super) fn all_neg_char_pair(&self, syntax: &QuantitySyntax, pieces: &[String]) -> bool {
        if pieces.len() < 3
            || !pieces
                .windows(2)
                .any(|pair| pair[0].chars().count() == 1 && pair[1].chars().count() == 1)
        {
            return false;
        }
        pieces.windows(2).all(|pair| {
            syntax
                .word_tag(&pair[1])
                .and_then(|tag| self.bounds(&pair[0], tag))
                .is_some_and(|(_, high)| high < 0.0)
        })
    }

    pub(super) fn transition_lifts(&self, syntax: &QuantitySyntax, terms: &[String]) -> (f32, f32) {
        let mut lifts = Vec::with_capacity(terms.len().saturating_sub(1));
        for pair in terms.windows(2) {
            if let Some(tag) = syntax.word_tag(&pair[1])
                && let Some((_, high)) = self.bounds(&pair[0], tag)
            {
                lifts.push(high.clamp(-4.0, 4.0));
            }
        }
        if lifts.is_empty() {
            (0.0, 0.0)
        } else {
            let min = lifts.iter().copied().fold(f64::INFINITY, f64::min) as f32;
            let mean = (lifts.iter().sum::<f64>() / lifts.len() as f64) as f32;
            (min, mean)
        }
    }

    pub(super) fn initial_rate_log(&self, first_term: &str) -> f32 {
        match self.ids.get(first_term) {
            Some(&id) if id < self.starts.len() => {
                let k = f64::from(self.starts[id]);
                let n = f64::from(self.occurrences[id]);
                ((k + 0.5) / (n + 50.0)).ln().clamp(-6.0, 0.0) as f32
            }
            _ => -3.0,
        }
    }

    // Restrict sentence-initial promotion to an attested adverb + predicate
    // followed by the same nominalized object. A bare participle is not an object.
    fn predicate_over_fragment(
        &self,
        syntax: &QuantitySyntax,
        good: &[Token],
        bad: &[Token],
    ) -> bool {
        good.len() >= 4
            && bad.len() >= 3
            && good[0].tag == syntax.roles.adverb
            && syntax.roles.verbs.contains(&good[1].tag)
            && good.last().is_some_and(|t| t.text == "的")
            && good[good.len() - 2].text.chars().count() >= 2
            && !good[2..]
                .iter()
                .any(|t| syntax.roles.verbs.contains(&t.tag))
            && !bad.iter().any(|t| syntax.roles.verbs.contains(&t.tag))
            && good[good.len() - 2..]
                .iter()
                .map(|t| &t.text)
                .eq(bad[bad.len() - 2..].iter().map(|t| &t.text))
            && self
                .initial_support(&good[0].text)
                .is_some_and(|(k, n)| k >= 8 && n >= 64)
    }

    pub(super) fn rejected_fragments(
        &self,
        syntax: &QuantitySyntax,
        choices: &[ProductDecodeCandidate],
        raw: &str,
        context: &str,
    ) -> Vec<String> {
        if !context.trim().is_empty() {
            return Vec::new();
        }
        let Some(winner) = choices
            .first()
            .filter(|c| c.consumed_input_bytes == raw.len())
        else {
            return Vec::new();
        };
        let good = syntax.tokens(&winner.candidate.term);
        choices
            .iter()
            .skip(1)
            .filter(|c| c.consumed_input_bytes == raw.len())
            .filter_map(|c| {
                let bad = syntax.tokens(&c.candidate.term);
                // Positive structural evidence is required. A corpus zero by itself
                // must never globally ban an unobserved sentence or a rare word.
                (local_alternative(&c.candidate, &winner.candidate, &bad, &good)
                    && self.predicate_over_fragment(syntax, &good, &bad)
                    && (self
                        .contrast(&good, &bad, None)
                        .is_some_and(|(gain, _)| gain >= 2_f64.ln())
                        || bad
                            .first()
                            .and_then(|t| self.initial_support(&t.text))
                            .is_some_and(|(k, n)| k == 0 && n >= 64)))
                .then(|| c.candidate.term.clone())
            })
            .collect()
    }
}

fn local_alternative(
    base: &Candidate,
    candidate: &Candidate,
    base_tokens: &[Token],
    tokens: &[Token],
) -> bool {
    let a = base.term.chars().collect::<Vec<_>>();
    let b = candidate.term.chars().collect::<Vec<_>>();
    if a.len() != b.len() || !(3..=16).contains(&a.len()) {
        return false;
    }
    let first = a.iter().zip(&b).position(|(x, y)| x != y);
    let last = a.iter().zip(&b).rposition(|(x, y)| x != y);
    let (Some(first), Some(last)) = (first, last) else {
        return false;
    };
    if last - first >= 3 {
        return false;
    }
    let mut start = 0;
    for term in base_tokens.iter().map(|t| &t.text) {
        let end = start + term.chars().count();
        if end - start >= 2 && (end <= first || start > last) && a[start..end] == b[start..end] {
            let mut offset = 0;
            if tokens.iter().map(|t| &t.text).any(|other| {
                let begin = offset;
                offset += other.chars().count();
                begin == start && offset == end && other == term
            }) {
                return true;
            }
        }
        start = end;
    }
    false
}

/// Tag similarity alone cannot turn the pieces of a word into a new phrase.
/// Require a multi-syllable span covering the changed text; the caller subsequently
/// verifies every edge of the proposed path against the trusted dictionary.
fn changed_span_has_lexical_support(
    lexicon: &Lexicon,
    base: &Candidate,
    candidate: &Candidate,
    span_words: &mut HashMap<(usize, usize), HashSet<String>>,
) -> io::Result<bool> {
    let old = base.term.chars().collect::<Vec<_>>();
    let new = candidate.term.chars().collect::<Vec<_>>();
    let Some(first) = old.iter().zip(&new).position(|(a, b)| a != b) else {
        return Ok(false);
    };
    let last = old.iter().zip(&new).rposition(|(a, b)| a != b).unwrap();
    let mut start = 0;
    for term in &candidate.terms {
        let end = start + term.chars().count();
        if end - start >= 2 && start <= first && end > last {
            return Ok(true);
        }
        start = end;
    }
    let syllables = candidate
        .pinyin
        .split_ascii_whitespace()
        .collect::<Vec<_>>();
    for start in first.saturating_sub(3)..=first {
        for end in (last + 1).max(start + 2)..=(start + 4).min(new.len()) {
            let word = new[start..end].iter().collect::<String>();
            if let std::collections::hash_map::Entry::Vacant(entry) = span_words.entry((start, end))
            {
                let words = lexicon
                    .query_dictionary_key(&syllables[start..end].join(" "), 64)?
                    .into_iter()
                    .filter(|c| c.source_role.is_trusted())
                    .map(|c| c.term)
                    .collect();
                entry.insert(words);
            }
            if span_words[&(start, end)].contains(&word) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    fn data() -> Data {
        let words = ["直流", "只", "留", "最新", "了"];
        let mut tag_counts = vec![100_000; 128];
        tag_counts[9] = 100_000;
        Data {
            schema: "cnime-path-sequence-v1".into(),
            source_lexicon_sha256: "A".repeat(64),
            words: words.map(str::to_owned).into(),
            totals: vec![1000; 5],
            rows: vec![
                vec![9, 2],
                vec![48, 800],
                vec![9, 600],
                vec![44, 800],
                vec![9, 700, 23, 50],
            ],
            left_totals: vec![1000; 5],
            left_rows: vec![vec![45, 2], vec![45, 500], vec![], vec![], vec![]],
            starts: vec![10, 80, 20, 5, 1],
            occurrences: vec![1100; 5],
            tag_counts,
            bigrams: vec![
                [23 * 128 + 45, 1000],
                [45 * 128 + 9, 700],
                [45 * 128 + 23, 50],
            ],
            trigrams: vec![
                [23 * 16384 + 45 * 128 + 9, 700],
                [23 * 16384 + 45 * 128 + 23, 50],
            ],
        }
    }
    #[test]
    fn data_guards_reject_duplicate_impossible_and_sparse_context_evidence() {
        let model = PathSequence::from_data(data()).unwrap();
        assert!(model.bounds("未收录", 9).is_none());
        assert_eq!(model.bounds("直流", 48).unwrap().0, f64::NEG_INFINITY);
        assert!(model.bounds("直流", 48).unwrap().1.is_finite());
        assert!(model.left_guard("留", "直流", 45).is_none());
        assert!(model.left_guard("只", "直流", 45).unwrap() > 0.0);
        assert!(model.validate_lexicon(Some(&"B".repeat(64))).is_ok());
        let mut d = data();
        d.rows[0].extend([9, 8]);
        assert!(PathSequence::from_data(d).is_err());
        let mut d = data();
        d.left_rows[0] = vec![45, 1001];
        assert!(PathSequence::from_data(d).is_err());
        let mut d = data();
        d.trigrams[0][1] = 1001;
        assert!(PathSequence::from_data(d).is_err());
        let mut d = data();
        d.starts[0] = d.occurrences[0] + 1;
        assert!(PathSequence::from_data(d).is_err());
        let mut d = data();
        d.starts.pop();
        assert!(PathSequence::from_data(d).is_err());
    }
    fn fixture() -> (
        PathSequence,
        QuantitySyntax,
        Lexicon,
        CandidateResolution,
        Vec<ProductDecodeCandidate>,
    ) {
        let model = PathSequence::from_data(data()).unwrap();
        let mut syntax = super::super::tests::model();
        syntax.roles.adverb = 9;
        syntax.roles.verbs = vec![48];
        for (word, tag) in [
            ("直流", 23),
            ("只", 9),
            ("留", 48),
            ("最新", 9),
            ("的", 44),
            ("版本", 23),
            ("了", 45),
        ] {
            let chars = word.chars().collect::<Vec<_>>();
            for n in 1..chars.len() {
                syntax
                    .words
                    .entry(chars[..n].iter().collect())
                    .or_insert(None);
            }
            syntax.words.insert(word.into(), Some((-1.0, tag)));
        }
        let source = [
            ("直流", "zhi liu", 1000.0),
            ("只留", "zhi liu", 300.0),
            ("只", "zhi", 10000.0),
            ("最新", "zui xin", 1000.0),
            ("的", "de", 1000.0),
        ]
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&source).unwrap()).unwrap();
        let make = |head: &str| {
            lexicon
                .compose_exact_path(
                    &[head, "最新", "的"].map(str::to_owned),
                    &["zhi liu", "zui xin", "de"].map(str::to_owned),
                )
                .unwrap()
                .unwrap()
        };
        let base = make("直流");
        let alternate = make("只留");
        // A higher-scoring representation contains an unverified edge. It must not
        // monopolize the surface before the lower-scoring valid path is checked.
        let mut unsupported = alternate.clone();
        unsupported.weight = base.weight;
        unsupported.terms = ["只", "留最新", "的"].map(str::to_owned).into();
        unsupported.term_pinyin = ["zhi", "liu zui xin", "de"].map(str::to_owned).into();
        let choices = vec![ProductDecodeCandidate {
            candidate: base.clone(),
            consumed_input_bytes: 14,
        }];
        let resolution = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            candidates: vec![base, unsupported, alternate],
            consumed_input_bytes: 14,
            correction: None,
            correction_count: 0,
            correction_cost: 0,
        };
        (model, syntax, lexicon, resolution, choices)
    }
    #[test]
    fn validates_paths_before_projection_preserves_scores_and_uses_context_only_when_supported() {
        let (model, syntax, lexicon, resolution, original) = fixture();
        let raw = "zhiliuzuixinde";
        let correct = resolution.candidates[2].clone();
        let mut empty = original.clone();
        assert!(
            model
                .decide(&syntax, &lexicon, &mut empty, &resolution, raw, "", 64)
                .unwrap()
        );
        assert_eq!(empty[0].candidate, correct);
        assert_eq!(empty[1], original[0]);
        assert_eq!(
            model.rejected_fragments(&syntax, &empty, raw, ""),
            ["直流最新的"]
        );
        assert!(
            model
                .rejected_fragments(&syntax, &empty, raw, "电源")
                .is_empty()
        );
        let mut contextual = original.clone();
        assert!(
            model
                .decide(
                    &syntax,
                    &lexicon,
                    &mut contextual,
                    &resolution,
                    raw,
                    "版本了，",
                    64
                )
                .unwrap()
        );
        assert_eq!(contextual[0].candidate, correct);
        assert_eq!(contextual[1], original[0]);
        let mut quoted = original.clone();
        assert!(
            !model
                .decide(
                    &syntax,
                    &lexicon,
                    &mut quoted,
                    &resolution,
                    raw,
                    "请照录“直流最新的”。",
                    64
                )
                .unwrap()
        );
        assert_eq!(quoted, original);
        let mut incomplete = resolution.clone();
        incomplete.consumed_input_bytes = 13;
        assert!(
            !model
                .decide(
                    &syntax,
                    &lexicon,
                    &mut quoted,
                    &incomplete,
                    "zhiliuzuixind",
                    "版本了，",
                    64
                )
                .unwrap()
        );
        let mut corrected = resolution.clone();
        corrected.correction_count = 1;
        assert!(
            !model
                .decide(
                    &syntax,
                    &lexicon,
                    &mut quoted,
                    &corrected,
                    raw,
                    "版本了，",
                    64
                )
                .unwrap()
        );
        let mut full = vec![original[0].clone(); 5];
        assert!(
            !model
                .decide(
                    &syntax,
                    &lexicon,
                    &mut full,
                    &resolution,
                    raw,
                    "版本了，",
                    5
                )
                .unwrap()
        );
    }
    #[test]
    fn recall_preserves_complete_top_three_even_when_a_prefix_is_interleaved() {
        let (model, syntax, lexicon, resolution, original) = fixture();
        let mut choices = vec![original[0].clone(); 3];
        choices[1].consumed_input_bytes = 6;
        assert!(
            model
                .decide(
                    &syntax,
                    &lexicon,
                    &mut choices,
                    &resolution,
                    "zhiliuzuixinde",
                    "设备",
                    64
                )
                .unwrap()
        );
        assert_eq!(choices[0], original[0]);
        assert_eq!(choices[2], original[0]);
        assert_eq!(choices[3].candidate.term, "只留最新的");
    }
    #[test]
    fn isolated_single_characters_do_not_supply_lexical_support_for_a_split_word() {
        let (_, _, lexicon, resolution, _) = fixture();
        let mut fragments = resolution.candidates[0].clone();
        fragments.term = "留只最新的".into();
        fragments.terms = ["留", "只", "最新", "的"].map(str::to_owned).into();
        fragments.term_pinyin = ["liu", "zhi", "zui xin", "de"].map(str::to_owned).into();
        fragments.pinyin = fragments.term_pinyin.join(" ");
        assert!(
            !changed_span_has_lexical_support(
                &lexicon,
                &resolution.candidates[0],
                &fragments,
                &mut HashMap::new()
            )
            .unwrap()
        );
        assert!(
            changed_span_has_lexical_support(
                &lexicon,
                &resolution.candidates[0],
                &resolution.candidates[2],
                &mut HashMap::new()
            )
            .unwrap()
        );
    }
    pub(crate) fn unsupported_fragment_fixture() -> QuantitySyntax {
        let words = ["间", "见", "好", "仓库", "男", "的", "喜欢"];
        let mut tag_counts = vec![10_000; 128];
        tag_counts[9] = 100_000;
        tag_counts[23] = 150_000;
        tag_counts[48] = 120_000;
        let seq_data = Data {
            schema: "cnime-path-sequence-v1".into(),
            source_lexicon_sha256: "A".repeat(64),
            words: words.map(str::to_owned).into(),
            totals: vec![5000, 5000, 5000, 1000, 5000, 5000, 1000],
            rows: vec![
                vec![9, 10],
                vec![9, 10],
                vec![23, 10],
                vec![],
                vec![9, 2500],
                vec![48, 300],
                vec![],
            ],
            left_totals: vec![1000; 7],
            left_rows: vec![vec![]; 7],
            starts: vec![20, 250, 400, 50, 800, 10, 100],
            occurrences: vec![5200, 5200, 5200, 1100, 5200, 5200, 1100],
            tag_counts,
            bigrams: vec![],
            trigrams: vec![],
        };
        let mut syntax = super::super::tests::model();
        for (word, score, tag) in [
            ("建好", -2.0, 48_u16),
            ("间", -3.0, 23),
            ("见", -3.0, 48),
            ("好", -2.5, 9),
            ("仓库", -2.0, 23),
            ("男", -3.0, 23),
            ("的", -1.5, 9),
            ("喜欢", -2.0, 48),
        ] {
            let chars = word.chars().collect::<Vec<_>>();
            for n in 1..chars.len() {
                syntax.words.entry(chars[..n].iter().collect()).or_insert(None);
            }
            syntax.words.insert(word.into(), Some((score, tag)));
        }
        syntax.path_sequence = Some(PathSequence::from_data(seq_data).unwrap());
        syntax
    }

    #[test]
    fn unsupported_fragmented_phrases_are_detected_and_real_phrases_are_spared() {
        let syntax = unsupported_fragment_fixture();
        let pieces = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(syntax.is_unsupported_fragmented_phrase(
            "间好仓库",
            &pieces(&["间", "好", "仓库"]),
            ""
        ));
        assert!(syntax.is_unsupported_fragmented_phrase(
            "间好仓库",
            &pieces(&["间", "好", "仓库"]),
            "我"
        ));
        assert!(syntax.is_unsupported_fragmented_phrase(
            "见好仓库",
            &pieces(&["见", "好", "仓库"]),
            ""
        ));
        assert!(!syntax.is_unsupported_fragmented_phrase(
            "建好仓库",
            &pieces(&["建好", "仓库"]),
            ""
        ));
        assert!(!syntax.is_unsupported_fragmented_phrase(
            "男的喜欢",
            &pieces(&["男", "的", "喜欢"]),
            ""
        ));
    }
    #[test]
    #[ignore = "requires CNIME_PATH_SEQUENCE_ASSET_TEST with the final fixed syntax asset"]
    fn external_asset_preserves_all_conditional_counts() {
        let mut package: serde_json::Value = serde_json::from_slice(
            &std::fs::read(std::env::var("CNIME_PATH_SEQUENCE_ASSET_TEST").unwrap()).unwrap(),
        )
        .unwrap();
        let d: Data = serde_json::from_value(package["path_sequence"].take()).unwrap();
        drop(package);
        let expected = d.rows.clone();
        let left = d.left_rows.clone();
        let bigrams = d.bigrams.clone();
        let trigrams = d.trigrams.clone();
        let starts = d.starts.clone();
        let occurrences = d.occurrences.clone();
        let model = PathSequence::from_data(d).unwrap();
        assert_eq!(starts, model.starts);
        assert_eq!(occurrences, model.occurrences);
        let mut count = 0;
        for (id, rows) in expected.iter().enumerate() {
            for p in rows.chunks_exact(2) {
                assert_eq!(
                    model.rows[id]
                        .iter()
                        .find(|r| r.0 == p[0] as u16)
                        .unwrap()
                        .1,
                    p[1]
                );
                count += 1;
            }
        }
        for (id, rows) in left.iter().enumerate() {
            for p in rows.chunks_exact(2) {
                assert_eq!(
                    model.left_rows[id]
                        .iter()
                        .find(|r| r.0 == p[0] as u16)
                        .unwrap()
                        .1,
                    p[1]
                );
                count += 1;
            }
        }
        for [k, n] in bigrams {
            assert_eq!(model.bigrams[&k], n);
            count += 1;
        }
        for [k, n] in trigrams {
            assert_eq!(model.trigrams[&k], n);
            count += 1;
        }
        println!("verified_path_sequence_observations={count}");
    }
}
