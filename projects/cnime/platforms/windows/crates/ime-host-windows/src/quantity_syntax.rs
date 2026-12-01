//! Narrow, data-backed ordering of existing homophonic quantity frames.
//! Display admission is separately enabled by audited boundary observations.
use super::ProductDecodeCandidate;
use serde::Deserialize;
use std::collections::HashMap;
use std::io;
use std::path::Path;

#[path = "boundary_admission.rs"]
mod boundary_admission;
#[path = "composition_evidence.rs"]
mod composition_evidence;
#[path = "exact_source_ranking.rs"]
mod exact_source_ranking;
#[path = "head_syntax.rs"]
mod head_syntax;
#[path = "path_sequence.rs"]
mod path_sequence;
#[path = "predicate_admission.rs"]
mod predicate_admission;
#[path = "primary_context_model.rs"]
mod primary_context_model;
#[path = "terminal_closure.rs"]
mod terminal_closure;

const MIN_PROFILE_OBSERVATIONS: u64 = 32;
const MIN_QUANTITY_OBSERVATIONS: u64 = 3;
const MIN_FRAGMENT_WORD_OBSERVATIONS: u64 = 10_000;
const MAX_FRAGMENT_UPPER_SUPPORT: f64 = 0.0005;
const MAX_SYNTAX_PACKAGE_BYTES: u64 = 64 * 1024 * 1024;

pub(super) fn explicit_reference(context: &str, term: &str) -> bool {
    exact_source_ranking::explicit_reference(context, term)
}

// Typed pinyin and candidate text stay out of the service log unless decode tracing is on
// (docs/07: production logs carry no text fields). The caller still logs a text-free
// `primary_path_decision request_id=` line whenever a rejection changes the list.
fn trace_rejected_whole(raw: &str, reason: &str, terms: &[String]) {
    if std::env::var_os("CNIME_TRACE_DECODE").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    for term in terms {
        println!("primary_rejected_whole raw={raw} reason={reason} term={term}");
    }
}

#[derive(Deserialize)]
struct Roles {
    pronoun: u16,
    adverb: u16,
    quantity: u16,
    classifier: u16,
    verbs: Vec<u16>,
}
#[derive(Deserialize)]
struct Package {
    schema: String,
    base_gap_max: f64,
    wilson_z: f64,
    total_frequency: u64,
    roles: Roles,
    tokenizer: Vec<(String, u32, u16)>,
    profiles: HashMap<String, [u64; 2]>,
    #[serde(default)]
    display_admission: Option<DisplayEvidence>,
    #[serde(default)]
    word_associations: Option<super::word_associations::WordAssociationData>,
    #[serde(default)]
    head_syntax: Option<head_syntax::HeadSyntaxData>,
    #[serde(default)]
    exact_source: Option<exact_source_ranking::Data>,
    #[serde(default)]
    predicate_admission: Option<predicate_admission::Data>,
    #[serde(default)]
    source_class_sha256: Option<String>,
    #[serde(default)]
    primary_context: Option<primary_context_model::Data>,
    #[serde(default)]
    boundary_admission: Option<boundary_admission::Data>,
    #[serde(default)]
    composition_evidence: Option<composition_evidence::Data>,
    #[serde(default)]
    path_sequence: Option<path_sequence::Data>,
}

#[derive(Deserialize)]
struct DisplayEvidence {
    schema: String,
    single_verb_totals: HashMap<String, u64>,
    single_verb_pairs: HashMap<String, u64>,
}

#[derive(Default, Debug)]
pub struct DisplayAdmission {
    pub rejected: usize,
    pub prefix_eligible: bool,
}

pub struct QuantitySyntax {
    roles: Roles,
    words: HashMap<String, Option<(f64, u16)>>,
    profiles: HashMap<String, [u64; 2]>,
    default_score: f64,
    maximum_gap: f64,
    z: f64,
    display_admission: Option<DisplayEvidence>,
    word_associations: Option<std::sync::Arc<super::word_associations::WordAssociations>>,
    head_syntax: Option<head_syntax::HeadSyntax>,
    exact_source: Option<exact_source_ranking::ExactSourceRanking>,
    predicate_admission: Option<predicate_admission::PredicateAdmission>,
    primary_context: Option<primary_context_model::ContextEvidence>,
    boundary_admission: Option<boundary_admission::BoundaryAdmission>,
    composition_evidence: Option<composition_evidence::Evidence>,
    path_sequence: Option<path_sequence::PathSequence>,
}
#[derive(Clone, Debug)]
pub(super) struct Token {
    pub(super) text: String,
    tag: u16,
}

pub fn interval(successes: u64, total: u64, z: f64) -> (f64, f64) {
    if total == 0 {
        return (0.0, 1.0);
    }
    let n = total as f64;
    let p = successes as f64 / n;
    let z2 = z * z;
    let denominator = 1.0 + z2 / n;
    let center = (p + z2 / (2.0 * n)) / denominator;
    let radius = z * ((p * (1.0 - p) / n + z2 / (4.0 * n * n)).sqrt()) / denominator;
    ((center - radius).max(0.0), (center + radius).min(1.0))
}

impl QuantitySyntax {
    pub(super) fn word_associations(
        &self,
    ) -> Option<std::sync::Arc<super::word_associations::WordAssociations>> {
        self.word_associations.clone()
    }
    pub fn load(path: &Path) -> io::Result<Self> {
        // Shipped LZMS-packed (docs/127); unpacking restores the exact JSON bytes.
        let bytes = super::packed_asset::read(path, MAX_SYNTAX_PACKAGE_BYTES)?;
        let package: Package = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        if let Some(evidence) = &package.display_admission {
            if evidence.schema != "cnime-candidate-admission-v1"
                || evidence.single_verb_totals.len() > 20_000
                || evidence.single_verb_pairs.len() > 200_000
                || evidence
                    .single_verb_totals
                    .iter()
                    .any(|(word, n)| word.chars().count() != 1 || *n == 0 || *n > 100_000_000)
                || evidence.single_verb_pairs.iter().any(|(pair, k)| {
                    pair.chars().count() != 2
                        || *k == 0
                        || pair
                            .chars()
                            .next()
                            .and_then(|c| evidence.single_verb_totals.get(&c.to_string()))
                            .is_none_or(|n| k > n)
                })
            {
                return Err(io::Error::other("invalid display boundary evidence"));
            }
        }
        if package.schema != "cnime-quantity-syntax-v1"
            || package.tokenizer.len() > 500_000
            || package.profiles.len() > 200_000
            || package.total_frequency == 0
            || !package.base_gap_max.is_finite()
            || !(0.0..=1.25).contains(&package.base_gap_max)
            || !package.wilson_z.is_finite()
            || !(1.96..=3.0).contains(&package.wilson_z)
            || [
                package.roles.pronoun,
                package.roles.adverb,
                package.roles.quantity,
                package.roles.classifier,
            ]
            .iter()
            .any(|tag| *tag >= 128)
            || package.roles.verbs.is_empty()
            || package.roles.verbs.len() > 16
            || package.roles.verbs.iter().any(|tag| *tag >= 128)
            || package
                .profiles
                .values()
                .any(|[n, k]| *n < 8 || *n > 100_000_000 || k > n)
        {
            return Err(io::Error::other("invalid bounded syntax package"));
        }
        let log_total = (package.total_frequency as f64).ln();
        let mut words = HashMap::new();
        for (word, frequency, tag) in package.tokenizer {
            if word.is_empty()
                || word.chars().count() > 64
                || frequency == 0
                || u64::from(frequency) > package.total_frequency
                || tag >= 128
            {
                return Err(io::Error::other("invalid syntax tokenizer entry"));
            }
            for (end, _) in word.char_indices().skip(1) {
                words.entry(word[..end].to_owned()).or_insert(None);
            }
            if words
                .insert(word, Some(((frequency as f64).ln() - log_total, tag)))
                .is_some_and(|entry| entry.is_some())
            {
                return Err(io::Error::other("duplicate syntax tokenizer word"));
            }
            if words.len() > 1_000_000 {
                return Err(io::Error::other("syntax tokenizer exceeds prefix bound"));
            }
        }
        let word_associations = package
            .word_associations
            .map(super::word_associations::WordAssociations::from_data)
            .transpose()?
            .map(std::sync::Arc::new);
        let head_syntax = package
            .head_syntax
            .map(|data| head_syntax::HeadSyntax::from_data(data, &words))
            .transpose()?;
        let exact_source = package
            .exact_source
            .map(exact_source_ranking::ExactSourceRanking::from_data)
            .transpose()?;
        let primary_context = package
            .primary_context
            .map(|data| {
                primary_context_model::ContextEvidence::from_data(
                    data,
                    package.source_class_sha256.as_deref(),
                )
            })
            .transpose()?;
        Ok(Self {
            roles: package.roles,
            words,
            profiles: package.profiles,
            default_score: -log_total,
            maximum_gap: package.base_gap_max,
            z: package.wilson_z,
            display_admission: package.display_admission,
            predicate_admission: package
                .predicate_admission
                .map(predicate_admission::PredicateAdmission::from_data)
                .transpose()?,
            boundary_admission: package
                .boundary_admission
                .map(boundary_admission::BoundaryAdmission::from_data)
                .transpose()?,
            word_associations,
            head_syntax,
            exact_source,
            primary_context,
            composition_evidence: package
                .composition_evidence
                .map(composition_evidence::Evidence::from_data)
                .transpose()?,
            path_sequence: package
                .path_sequence
                .map(path_sequence::PathSequence::from_data)
                .transpose()?,
        })
    }
    pub(super) fn recover_composition(
        &self,
        lexicon: &ime_lexicon::Lexicon,
        choices: &mut Vec<ProductDecodeCandidate>,
        resolution: &ime_lexicon::CandidateResolution,
        raw: &str,
        context: &str,
        limit: usize,
    ) -> io::Result<bool> {
        self.composition_evidence
            .as_ref()
            .map_or(Ok(false), |model| {
                model.recover(self, lexicon, choices, resolution, raw, context, limit)
            })
    }
    pub(super) fn decide_paths(
        &self,
        lexicon: &ime_lexicon::Lexicon,
        choices: &mut Vec<ProductDecodeCandidate>,
        resolution: &ime_lexicon::CandidateResolution,
        raw: &str,
        context: &str,
        limit: usize,
    ) -> io::Result<bool> {
        if resolution.kind != ime_lexicon::CandidateResolutionKind::Decoded
            || resolution.correction_count != 0
            || resolution.correction_cost != 0
            || resolution.correction.is_some()
            || resolution.consumed_input_bytes != raw.len()
            || limit < 5
        {
            return Ok(false);
        }
        let mut rejected =
            terminal_closure::decide(lexicon, choices, resolution, raw, context, limit)?;
        trace_rejected_whole(raw, "terminal_closure", &rejected);
        let mut changed = !rejected.is_empty();
        if let Some(model) = &self.path_sequence {
            changed |= model.decide(self, lexicon, choices, resolution, raw, context, limit)?;
            let fragments = model.rejected_fragments(self, choices, raw, context);
            trace_rejected_whole(raw, "predicate_frame", &fragments);
            rejected.extend(fragments);
        }
        if let Some(model) = &self.composition_evidence {
            let quantities = model.rejected_quantities(self, lexicon, choices, raw, context)?;
            trace_rejected_whole(raw, "quantity_frame", &quantities);
            rejected.extend(quantities);
        }
        let before = choices.len();
        choices.retain(|c| {
            c.consumed_input_bytes != raw.len() || !rejected.contains(&c.candidate.term)
        });
        Ok(changed || before != choices.len())
    }
    pub(super) fn reorder_head(
        &self,
        lexicon: &ime_lexicon::Lexicon,
        choices: &mut Vec<ProductDecodeCandidate>,
        resolution: &ime_lexicon::CandidateResolution,
        raw: &str,
        context: &str,
        limit: usize,
    ) -> io::Result<bool> {
        self.head_syntax.as_ref().map_or(Ok(false), |model| {
            model.reorder(self, lexicon, choices, resolution, raw, context, limit)
        })
    }
    pub(super) fn reorder_exact_source(
        &self,
        choices: &mut Vec<ProductDecodeCandidate>,
        resolution: &ime_lexicon::CandidateResolution,
        raw: &str,
        context: &str,
    ) -> bool {
        self.exact_source
            .as_ref()
            .is_some_and(|model| model.reorder(choices, resolution, raw, context))
    }
    pub(super) fn validate_lexicon(&self, hash: Option<&str>) -> io::Result<()> {
        self.exact_source
            .as_ref()
            .map_or(Ok(()), |model| model.validate_lexicon(hash))?;
        self.primary_context
            .as_ref()
            .map_or(Ok(()), |model| model.validate_lexicon(hash))?;
        self.composition_evidence
            .as_ref()
            .map_or(Ok(()), |model| model.validate_lexicon(hash))?;
        self.path_sequence
            .as_ref()
            .map_or(Ok(()), |model| model.validate_lexicon(hash))
    }
    pub(super) fn context_choice(
        &self,
        choices: &[ProductDecodeCandidate],
        raw: &str,
        context: &str,
    ) -> Option<usize> {
        self.primary_context
            .as_ref()?
            .choose(self, choices, raw, context)
    }

    pub(super) fn is_quantity_classifier(&self, num: &str, clf: &str) -> bool {
        if clf.chars().count() != 1
            || matches!(
                clf,
                "的" | "地"
                    | "得"
                    | "了"
                    | "着"
                    | "过"
                    | "吗"
                    | "呢"
                    | "吧"
                    | "啊"
                    | "哦"
                    | "嗯"
                    | "诶"
            )
        {
            return false;
        }
        self.words
            .get(clf)
            .and_then(|entry| *entry)
            .is_some_and(|(_, tag)| tag == self.roles.classifier)
            || self
                .words
                .get(&format!("{num}{clf}"))
                .and_then(|entry| *entry)
                .is_some_and(|(_, tag)| tag == self.roles.quantity)
    }

    pub(super) fn allows_learned_lexical_term(&self, text: &str) -> bool {
        let tokens = self.tokens(text);
        !tokens.is_empty()
            && !tokens.iter().any(|token| {
                self.roles.verbs.contains(&token.tag)
                    || [
                        self.roles.pronoun,
                        self.roles.adverb,
                        self.roles.quantity,
                        self.roles.classifier,
                    ]
                    .contains(&token.tag)
                    || self
                        .head_syntax
                        .as_ref()
                        .is_some_and(|model| model.is_function_tag(token.tag))
            })
    }
    pub(super) fn admit_default_candidates(
        &self,
        choices: &mut Vec<ProductDecodeCandidate>,
        resolution: &ime_lexicon::CandidateResolution,
        raw: &str,
        context: &str,
    ) -> usize {
        let exact = self.exact_source.as_ref().map_or(0, |model| {
            model.admit_default(choices, resolution, raw, context, |word| {
                self.words.get(word).is_some_and(Option::is_some)
                    || self.is_productive_short_phrase(word)
            })
        });
        exact
            + self.predicate_admission.as_ref().map_or(0, |model| {
                model.admit(self, choices, resolution, raw, context)
            })
            + self.boundary_admission.as_ref().map_or(0, |model| {
                model.admit(self, choices, resolution, raw, context)
            })
    }
    fn is_productive_short_phrase(&self, text: &str) -> bool {
        let tokens = self.tokens(text);
        tokens.len() > 1
            && tokens.iter().all(|token| token.tag < 128)
            && tokens.iter().any(|token| {
                self.roles.verbs.contains(&token.tag)
                    || [
                        self.roles.pronoun,
                        self.roles.adverb,
                        self.roles.quantity,
                        self.roles.classifier,
                    ]
                    .contains(&token.tag)
                    || self
                        .head_syntax
                        .as_ref()
                        .is_some_and(|model| model.is_function_tag(token.tag))
            })
    }
    pub(super) fn word_tag(&self, word: &str) -> Option<u16> {
        self.words
            .get(word)
            .and_then(|entry| *entry)
            .map(|(_, tag)| tag)
    }

    pub(crate) fn starts_with_pronoun(&self, text: &str) -> bool {
        self.tokens(text)
            .first()
            .is_some_and(|token| token.tag == self.roles.pronoun)
    }

    /// Whether a multi-word path is a fragmented non-phrase that both its own segmentation and the
    /// syntax tokenizer reject on sentence-initial bound characters or all-negative word-to-tag
    /// transitions (docs/163). Requiring both segmentations to agree spares greedy dictionary
    /// splits whose surface forms a valid phrase (男生|会在|意 vs 男生|会|在意).
    pub(crate) fn is_unsupported_fragmented_phrase(
        &self,
        text: &str,
        terms: &[String],
        context: &str,
    ) -> bool {
        if terms.len() < 2 {
            return false;
        }
        let Some(model) = &self.path_sequence else {
            return false;
        };
        let has_context = !context.trim().is_empty();
        let tokenized = self
            .tokens(text)
            .into_iter()
            .map(|token| token.text)
            .collect::<Vec<_>>();
        (model.starts_stranded(terms, has_context)
            && model.starts_stranded(&tokenized, has_context))
            || (model.all_neg_char_pair(self, terms)
                && model.all_neg_char_pair(self, &tokenized))
    }

    /// 8 statistical features fed alongside character & BMES embeddings into
    /// `PhrasePlausibilityModel` (docs/164, matching `StatExtractor.encode` in training).
    pub(crate) fn plausibility_stat_features(
        syntax: Option<&Self>,
        context: &str,
        text: &str,
        terms: &[String],
    ) -> [f32; ime_model_ort::PLAUSIBILITY_STAT_DIM] {
        let has_ctx = if context.trim().is_empty() { 0.0 } else { 1.0 };
        let n_chars = text.chars().count().max(1) as f32;
        let covered = terms
            .iter()
            .map(|term| term.chars().count())
            .filter(|&len| len >= 2)
            .sum::<usize>() as f32;
        let n_terms = terms.len().max(1) as f32;
        let n_single = terms
            .iter()
            .filter(|term| term.chars().count() == 1)
            .count() as f32;
        let (min_lift, mean_lift, init_rate_log) = match syntax.and_then(|s| s.path_sequence.as_ref().zip(Some(s))) {
            Some((model, syntax)) => {
                let (min_lift, mean_lift) = model.transition_lifts(syntax, terms);
                let init_rate = if has_ctx == 0.0
                    && let Some(first) = terms.first()
                {
                    model.initial_rate_log(first)
                } else {
                    0.0
                };
                (min_lift, mean_lift, init_rate)
            }
            None => (0.0, 0.0, 0.0),
        };
        let bound_no_ctx = if has_ctx == 0.0
            && terms.first().is_some_and(|first| {
                let mut chars = first.chars();
                matches!(
                    (chars.next(), chars.next()),
                    (Some(only), None) if crate::bound_characters::is_bound(only)
                )
            }) {
            1.0
        } else {
            0.0
        };
        [
            has_ctx,
            covered / n_chars,
            n_single / n_terms,
            n_terms / n_chars,
            min_lift,
            mean_lift,
            init_rate_log,
            bound_no_ctx,
        ]
    }

    pub(super) fn tokens(&self, text: &str) -> Vec<Token> {
        let mut offsets = text
            .char_indices()
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        offsets.push(text.len());
        let length = offsets.len() - 1;
        let mut route = vec![(0.0, length, u16::MAX); length + 1];
        for start in (0..length).rev() {
            let mut best = None;
            for end in start + 1..=length {
                let Some(entry) = self.words.get(&text[offsets[start]..offsets[end]]) else {
                    break;
                };
                if let Some((score, tag)) = entry {
                    let choice = (*score + route[end].0, end, *tag);
                    if best.is_none_or(|old: (f64, usize, u16)| {
                        choice.0 > old.0 || (choice.0 == old.0 && choice.1 > old.1)
                    }) {
                        best = Some(choice)
                    }
                }
            }
            route[start] =
                best.unwrap_or((self.default_score + route[start + 1].0, start + 1, u16::MAX));
        }
        let mut tokens = Vec::new();
        let mut start = 0;
        while start < length {
            let (_, end, tag) = route[start];
            tokens.push(Token {
                text: text[offsets[start]..offsets[end]].to_owned(),
                tag,
            });
            start = end;
        }
        tokens
    }
    fn complete_quantity(&self, token: &Token) -> bool {
        token.tag == self.roles.quantity
            && token.text.chars().count() >= 2
            && token
                .text
                .chars()
                .last()
                .and_then(|last| self.words.get(&last.to_string()))
                .and_then(|entry| *entry)
                .is_some_and(|(_, tag)| tag == self.roles.classifier)
    }
    fn supported_alternative(&self, base: &[Token], alternative: &[Token]) -> bool {
        if base.len() != alternative.len() || base.len() < 3 {
            return false;
        }
        let changes = base
            .iter()
            .zip(alternative)
            .enumerate()
            .filter_map(|(index, (a, b))| (a.text != b.text).then_some(index))
            .collect::<Vec<_>>();
        let [changed] = changes.as_slice() else {
            return false;
        };
        let index = *changed;
        if index == 0
            || index + 1 >= base.len()
            || base[index - 1].tag != self.roles.pronoun
            || base[index].tag != self.roles.adverb
            || !self.roles.verbs.contains(&alternative[index].tag)
            || !self.complete_quantity(&base[index + 1])
            || base[index + 2..]
                .iter()
                .any(|token| self.roles.verbs.contains(&token.tag))
        {
            return false;
        }
        self.quantity_support_dominates(&base[index].text, &alternative[index].text)
    }

    fn quantity_support_dominates(&self, base: &str, alternative: &str) -> bool {
        let Some([base_n, base_k]) = self.profiles.get(base) else {
            return false;
        };
        let Some([alternative_n, alternative_k]) = self.profiles.get(alternative) else {
            return false;
        };
        if *base_n < MIN_PROFILE_OBSERVATIONS
            || *alternative_n < MIN_PROFILE_OBSERVATIONS
            || *alternative_k < MIN_QUANTITY_OBSERVATIONS
        {
            return false;
        }
        let (_, base_upper) = interval(*base_k, *base_n, self.z);
        let (alternative_lower, _) = interval(*alternative_k, *alternative_n, self.z);
        alternative_lower > base_upper
    }

    fn positive_quantity_window(
        &self,
        candidate: &ime_lexicon::Candidate,
        tokens: &[Token],
    ) -> Option<usize> {
        if candidate.score_kind != ime_lexicon::CandidateScoreKind::DecoderLogScore
            || !candidate.source_role.is_trusted()
            || !candidate.base_log_score().is_finite()
            || candidate.terms.len() != candidate.term_pinyin.len()
            || candidate.terms.concat() != candidate.term
            || candidate.term_pinyin.join(" ") != candidate.pinyin
            || !candidate
                .terms
                .iter()
                .eq(tokens.iter().map(|token| &token.text))
        {
            return None;
        }
        (1..tokens.len().saturating_sub(1)).find(|&i| {
            tokens[i - 1].tag == self.roles.pronoun
                && self.roles.verbs.contains(&tokens[i].tag)
                && tokens[i].text.chars().count() >= 2
                && self.complete_quantity(&tokens[i + 1])
                && !tokens[i + 2..]
                    .iter()
                    .any(|token| self.roles.verbs.contains(&token.tag))
                && self.profiles.get(&tokens[i].text).is_some_and(|[n, k]| {
                    *n >= MIN_PROFILE_OBSERVATIONS && *k >= MIN_QUANTITY_OBSERVATIONS
                })
        })
    }

    fn unsupported_verb_fragment(
        &self,
        winner: &ime_lexicon::Candidate,
        tokens: &[Token],
        index: usize,
        other: &ime_lexicon::Candidate,
    ) -> bool {
        let Some(evidence) = &self.display_admission else {
            return false;
        };
        if tokens[index].text.chars().count() != 2
            || winner.term_pinyin[index].split_ascii_whitespace().count() != 2
            || other.terms.len() != other.term_pinyin.len()
            || other.terms.concat() != other.term
            || other.term_pinyin.join(" ") != other.pinyin
            || other
                .terms
                .iter()
                .zip(&other.term_pinyin)
                .any(|(word, reading)| {
                    word.chars().count() != reading.split_ascii_whitespace().count()
                })
        {
            return false;
        }
        let head = tokens[..index]
            .iter()
            .map(|t| t.text.as_str())
            .collect::<String>();
        let tail = tokens[index + 1..]
            .iter()
            .map(|t| t.text.as_str())
            .collect::<String>();
        let Some(fragment) = other
            .term
            .strip_prefix(&head)
            .and_then(|rest| rest.strip_suffix(&tail))
        else {
            return false;
        };
        // Known words and explicitly recalled intact words remain legitimate alternatives.
        if fragment == tokens[index].text
            || fragment.chars().count() != 2
            || self.words.get(fragment).is_some_and(Option::is_some)
            || other.terms.iter().any(|word| word == fragment)
        {
            return false;
        }
        let letters = fragment.chars().map(|c| c.to_string()).collect::<Vec<_>>();
        if !letters.iter().all(|letter| {
            self.words
                .get(letter)
                .and_then(|entry| *entry)
                .is_some_and(|(_, tag)| self.roles.verbs.contains(&tag))
        }) {
            return false;
        }
        let Some(total) = evidence.single_verb_totals.get(&letters[0]).copied() else {
            return false;
        };
        // An unseen rare pair is unknown. Only ample observations can support rejection.
        total >= MIN_FRAGMENT_WORD_OBSERVATIONS
            && interval(
                evidence
                    .single_verb_pairs
                    .get(fragment)
                    .copied()
                    .unwrap_or(0),
                total,
                self.z,
            )
            .1 < MAX_FRAGMENT_UPPER_SUPPORT
    }

    pub fn admit_display(
        &self,
        choices: &mut Vec<ProductDecodeCandidate>,
        raw_bytes: usize,
    ) -> DisplayAdmission {
        if self.display_admission.is_none() {
            return DisplayAdmission::default();
        }
        let Some(winner) = choices
            .first()
            .filter(|c| c.consumed_input_bytes == raw_bytes)
            .map(|c| c.candidate.clone())
        else {
            return DisplayAdmission::default();
        };
        let tokens = self.tokens(&winner.term);
        let Some(index) = self.positive_quantity_window(&winner, &tokens) else {
            return DisplayAdmission::default();
        };
        let before = choices.len();
        choices.retain(|choice| {
            let other = &choice.candidate;
            if choice.consumed_input_bytes != raw_bytes
                || other.stable_id == winner.stable_id
                || other.pinyin != winner.pinyin
                || other.score_kind != ime_lexicon::CandidateScoreKind::DecoderLogScore
                || !other.base_log_score().is_finite()
                || other.terms.len() != other.term_pinyin.len()
                || other.terms.concat() != other.term
                || other.term_pinyin.join(" ") != other.pinyin
                || other
                    .terms
                    .iter()
                    .zip(&other.term_pinyin)
                    .any(|(word, reading)| {
                        word.chars().count() != reading.split_ascii_whitespace().count()
                    })
            {
                return true;
            }
            let other_tokens = self.tokens(&other.term);
            // Display rejection uses local word-class observations, not a comparison of
            // decoder scores across different segmentations. Equal character/syllable spans
            // locate the same phonetic slots even when a numeric suffix is split differently.
            let weaker_frame = other_tokens.len() == tokens.len()
                && other_tokens[..index]
                    .iter()
                    .zip(&tokens[..index])
                    .all(|(a, b)| a.text == b.text)
                && other_tokens[index].tag == self.roles.adverb
                && other_tokens[index].text.chars().count() == tokens[index].text.chars().count()
                && other_tokens[index + 1].tag == self.roles.quantity
                && other_tokens[index + 1].text.chars().count()
                    == tokens[index + 1].text.chars().count()
                && !other_tokens[index + 2..]
                    .iter()
                    .any(|token| self.roles.verbs.contains(&token.tag))
                && self.quantity_support_dominates(&other_tokens[index].text, &tokens[index].text);
            !weaker_frame && !self.unsupported_verb_fragment(&winner, &tokens, index, other)
        });
        DisplayAdmission {
            rejected: before - choices.len(),
            prefix_eligible: true,
        }
    }
    pub fn reorder(
        &self,
        choices: &mut Vec<ProductDecodeCandidate>,
        recalled: &[ime_lexicon::Candidate],
        raw_bytes: usize,
        limit: usize,
    ) -> bool {
        let Some(base) = choices.first() else {
            return false;
        };
        if limit < 2
            || base.consumed_input_bytes != raw_bytes
            || base.candidate.score_kind != ime_lexicon::CandidateScoreKind::DecoderLogScore
        {
            return false;
        }
        let tokens = self.tokens(&base.candidate.term);
        if !tokens.windows(3).any(|window| {
            window[0].tag == self.roles.pronoun
                && window[1].tag == self.roles.adverb
                && self.complete_quantity(&window[2])
        }) {
            return false;
        }
        let mut best = None;
        for candidate in choices
            .iter()
            .filter(|choice| choice.consumed_input_bytes == raw_bytes)
            .map(|choice| &choice.candidate)
            .chain(recalled.iter())
        {
            if candidate.term == base.candidate.term
                || candidate.pinyin != base.candidate.pinyin
                || !candidate.source_role.is_trusted()
                || !candidate.base_log_score().is_finite()
            {
                continue;
            }
            let alternative_tokens = self.tokens(&candidate.term);
            if !candidate
                .terms
                .iter()
                .eq(alternative_tokens.iter().map(|token| &token.text))
            {
                continue;
            }
            // Compare real paths on the same linguistic boundaries. A merged prefix block must
            // not lend its word-length reward to a different segmentation during this comparison.
            // No score is synthesized when the matching baseline path was not recalled.
            let aligned_base = choices
                .iter()
                .filter(|choice| choice.consumed_input_bytes == raw_bytes)
                .map(|choice| &choice.candidate)
                .chain(recalled.iter())
                .filter(|path| {
                    path.term == base.candidate.term
                        && path.pinyin == candidate.pinyin
                        && path.term_pinyin == candidate.term_pinyin
                        && path.terms.iter().eq(tokens.iter().map(|token| &token.text))
                })
                .map(|path| path.base_log_score())
                .filter(|score| score.is_finite())
                .max_by(f64::total_cmp);
            if aligned_base
                .is_none_or(|score| (score - candidate.base_log_score()).abs() > self.maximum_gap)
            {
                continue;
            }
            if self.supported_alternative(&tokens, &alternative_tokens)
                && best.is_none_or(|old: &ime_lexicon::Candidate| {
                    candidate.base_log_score() > old.base_log_score()
                })
            {
                best = Some(candidate)
            }
        }
        if let Some(selected) = best.cloned() {
            choices.retain(|choice| {
                choice.candidate.stable_id != selected.stable_id
                    && choice.candidate.term != selected.term
            });
            choices.insert(
                0,
                ProductDecodeCandidate {
                    candidate: selected,
                    consumed_input_bytes: raw_bytes,
                },
            );
            let mut whole = 0;
            choices.retain(|choice| {
                if choice.consumed_input_bytes != raw_bytes {
                    return true;
                }
                whole += 1;
                whole <= super::MAX_PRODUCT_HOMEPAGE_COMPOSITION_CANDIDATES
            });
            choices.truncate(limit);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    pub(crate) use super::path_sequence::tests::unsupported_fragment_fixture;
    pub(super) fn model() -> QuantitySyntax {
        let mut words = HashMap::new();
        words.insert("份".to_owned(), Some((-1.0, 4)));
        let profiles = HashMap::from([
            ("甲处".to_owned(), [1500, 6]),
            ("甲出".to_owned(), [160, 6]),
            ("罕词".to_owned(), [8, 1]),
        ]);
        QuantitySyntax {
            roles: Roles {
                pronoun: 0,
                adverb: 1,
                verbs: vec![2],
                quantity: 3,
                classifier: 4,
            },
            words,
            profiles,
            default_score: -10.0,
            maximum_gap: 1.25,
            z: 1.96,
            display_admission: None,
            word_associations: None,
            head_syntax: None,
            exact_source: None,
            predicate_admission: None,
            primary_context: None,
            composition_evidence: None,
            path_sequence: None,
            boundary_admission: None,
        }
    }
    fn token(text: &str, tag: u16) -> Token {
        Token {
            text: text.to_owned(),
            tag,
        }
    }
    #[test]
    fn corpus_uncertainty_keeps_weak_evidence_from_qualifying() {
        let (_, base_upper) = interval(6, 1500, 1.96);
        let (supported_lower, _) = interval(6, 160, 1.96);
        let (rare_lower, _) = interval(1, 128, 1.96);
        assert!(supported_lower > base_upper);
        assert!(rare_lower < supported_lower);
        assert_eq!(interval(0, 0, 1.96), (0.0, 1.0));
    }

    #[test]
    fn automatic_dictionary_injection_does_not_turn_grammatical_frames_into_words() {
        let mut m = model();
        for (word, tag) in [
            ("甲", 5),
            ("乙", 5),
            ("丙", m.roles.pronoun),
            ("丁", m.roles.verbs[0]),
        ] {
            m.words.insert(word.into(), Some((-1.0, tag)));
        }
        assert!(m.allows_learned_lexical_term("甲乙"));
        assert!(!m.allows_learned_lexical_term("丙乙"));
        assert!(!m.allows_learned_lexical_term("丁乙"));
    }

    fn display_fixture() -> QuantitySyntax {
        let mut m = model();
        for (word, tag) in [
            ("我", 0),
            ("甲处", 1),
            ("甲出", 2),
            ("甲", 2),
            ("乙", 2),
            ("丁", 2),
            ("甲申", 2),
            ("一份", 3),
            ("一分", 3),
        ] {
            for (end, _) in word.char_indices().skip(1) {
                m.words.entry(word[..end].to_owned()).or_insert(None);
            }
            m.words.insert(word.to_owned(), Some((-1.0, tag)));
        }
        m.display_admission = Some(DisplayEvidence {
            schema: "cnime-candidate-admission-v1".into(),
            single_verb_totals: HashMap::from([("甲".into(), 100_000)]),
            single_verb_pairs: HashMap::from([("甲丁".into(), 200)]),
        });
        m
    }

    fn display_choice(
        id: u64,
        words: &[&str],
        readings: &[&str],
        score: f32,
        consumed: usize,
    ) -> ProductDecodeCandidate {
        ProductDecodeCandidate {
            candidate: ime_lexicon::Candidate {
                stable_id: id,
                term: words.concat(),
                pinyin: readings.join(" "),
                weight: score,
                score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
                source_role: ime_lexicon::LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: 4,
                    total_syllables: 5,
                },
                terms: words.iter().map(|v| v.to_string()).collect(),
                term_pinyin: readings.iter().map(|v| v.to_string()).collect(),
            },
            consumed_input_bytes: consumed,
        }
    }

    #[test]
    fn display_removes_supported_contradictions_without_removing_ambiguity_or_partials() {
        let m = display_fixture();
        let good = display_choice(
            1,
            &["我", "甲出", "一份"],
            &["wo", "jia chu", "yi fen"],
            22.2,
            14,
        );
        let bad_frame = display_choice(
            2,
            &["我", "甲处", "一份"],
            &["wo", "jia chu", "yi fen"],
            23.0,
            14,
        );
        let bad_split = display_choice(
            3,
            &["我甲", "乙", "一份"],
            &["wo jia", "chu", "yi fen"],
            22.3,
            14,
        );
        let frequent = display_choice(
            4,
            &["我", "甲", "丁", "一份"],
            &["wo", "jia", "chu", "yi fen"],
            22.0,
            14,
        );
        let unknown = display_choice(
            5,
            &["我", "甲", "丙", "一份"],
            &["wo", "jia", "chu", "yi fen"],
            22.0,
            14,
        );
        let intact = display_choice(
            6,
            &["我", "甲申", "一份"],
            &["wo", "jia chu", "yi fen"],
            22.0,
            14,
        );
        let partial = display_choice(7, &["我", "甲处"], &["wo", "jia chu"], 20.0, 8);
        let mut direct = bad_split.clone();
        direct.candidate.stable_id = 8;
        direct.candidate.score_kind = ime_lexicon::CandidateScoreKind::LexiconFrequency;
        let mut choices = vec![
            good, bad_frame, bad_split, frequent, unknown, intact, partial, direct,
        ];
        let result = m.admit_display(&mut choices, 14);
        assert_eq!(result.rejected, 2);
        assert!(result.prefix_eligible);
        assert_eq!(
            choices
                .iter()
                .map(|c| c.candidate.stable_id)
                .collect::<Vec<_>>(),
            vec![1, 4, 5, 6, 7, 8]
        );
        assert_eq!(
            choices
                .iter()
                .find(|c| c.candidate.stable_id == 7)
                .unwrap()
                .consumed_input_bytes,
            8
        );
        let good = display_choice(
            1,
            &["我", "甲出", "一份"],
            &["wo", "jia chu", "yi fen"],
            22.2,
            14,
        );
        let alternate_quantity = display_choice(
            9,
            &["我", "甲处", "一分"],
            &["wo", "jia chu", "yi fen"],
            23.0,
            14,
        );
        let mut choices = vec![good, alternate_quantity];
        assert_eq!(m.admit_display(&mut choices, 14).rejected, 1);
        let good = display_choice(
            1,
            &["我", "甲出", "一份"],
            &["wo", "jia chu", "yi fen"],
            22.2,
            14,
        );
        let split_quantity = display_choice(
            10,
            &["我甲处", "一", "分"],
            &["wo jia chu", "yi", "fen"],
            30.0,
            14,
        );
        // Admission compares local word-class evidence, never invents a matching decoder
        // score for this different segmentation or treats a length bonus as confidence.
        assert_eq!(
            m.admit_display(&mut vec![good, split_quantity], 14)
                .rejected,
            1
        );
    }

    #[test]
    fn display_abstains_for_sparse_evidence_unfinished_quantities_predicates_and_old_assets() {
        let mut m = display_fixture();
        let good = display_choice(
            1,
            &["我", "甲出", "一份"],
            &["wo", "jia chu", "yi fen"],
            22.2,
            14,
        );
        let bad = display_choice(
            2,
            &["我", "甲", "乙", "一份"],
            &["wo", "jia", "chu", "yi fen"],
            22.3,
            14,
        );
        m.display_admission
            .as_mut()
            .unwrap()
            .single_verb_totals
            .insert("甲".into(), 100);
        assert_eq!(
            m.admit_display(&mut vec![good.clone(), bad.clone()], 14)
                .rejected,
            0
        );
        m.profiles.insert("甲出".into(), [8, 1]);
        assert!(
            !m.admit_display(&mut vec![good.clone(), bad.clone()], 14)
                .prefix_eligible
        );
        m.profiles.insert("甲出".into(), [160, 6]);
        for text in [vec!["我", "甲出", "一"], vec!["我", "甲出", "一份", "甲出"]] {
            let mut winner = good.clone();
            winner.candidate.term = text.concat();
            winner.candidate.terms = text.iter().map(|s| s.to_string()).collect();
            assert!(!m.admit_display(&mut vec![winner], 14).prefix_eligible);
        }
        m.display_admission = None;
        assert!(!m.admit_display(&mut vec![good, bad], 14).prefix_eligible);
    }
    #[test]
    fn only_one_anchored_word_change_with_a_complete_quantity_is_eligible() {
        let model = model();
        let base = vec![token("我", 0), token("甲处", 1), token("一份", 3)];
        let candidate = vec![token("我", 0), token("甲出", 2), token("一份", 3)];
        assert!(model.supported_alternative(&base, &candidate));
        let mut other = candidate.clone();
        other[0].text = "你".to_owned();
        assert!(!model.supported_alternative(&base, &other));
        let mut unfinished = base.clone();
        unfinished[2].text = "一".to_owned();
        let mut unfinished_candidate = candidate.clone();
        unfinished_candidate[2].text = "一".to_owned();
        assert!(!model.supported_alternative(&unfinished, &unfinished_candidate));
        let mut predicate = base.clone();
        predicate.push(token("送", 2));
        let mut predicate_candidate = candidate.clone();
        predicate_candidate.push(token("送", 2));
        assert!(!model.supported_alternative(&predicate, &predicate_candidate));
        let mut sparse = candidate.clone();
        sparse[1].text = "未知词".to_owned();
        assert!(!model.supported_alternative(&base, &sparse));
        sparse[1].text = "罕词".to_owned();
        assert!(!model.supported_alternative(&base, &sparse));
    }

    #[test]
    fn recalled_selection_keeps_original_ids_consumption_and_partial_choices() {
        let mut model = model();
        for (word, tag) in [("我", 0), ("甲处", 1), ("甲出", 2), ("一份", 3)] {
            for (end, _) in word.char_indices().skip(1) {
                model.words.entry(word[..end].to_owned()).or_insert(None);
            }
            model.words.insert(word.to_owned(), Some((-1.0, tag)));
        }
        let candidate = |id, text: &str, weight| ime_lexicon::Candidate {
            stable_id: id,
            term: text.to_owned(),
            pinyin: "wo jia chu yi fen".to_owned(),
            weight,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: ime_lexicon::LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 4,
                total_syllables: 5,
            },
            terms: vec![
                "我".into(),
                text.chars().skip(1).take(2).collect(),
                "一份".into(),
            ],
            term_pinyin: vec!["wo".into(), "jia chu".into(), "yi fen".into()],
        };
        let base = candidate(41, "我甲处一份", 23.0);
        let good = candidate(42, "我甲出一份", 22.2);
        let partial = candidate(43, "我", 10.0);
        let initial = vec![
            ProductDecodeCandidate {
                candidate: base.clone(),
                consumed_input_bytes: 14,
            },
            ProductDecodeCandidate {
                candidate: partial,
                consumed_input_bytes: 2,
            },
        ];
        let mut choices = initial.clone();
        assert!(model.reorder(&mut choices, std::slice::from_ref(&good), 14, 64));
        assert_eq!(
            choices
                .iter()
                .map(|choice| (choice.candidate.stable_id, choice.consumed_input_bytes))
                .collect::<Vec<_>>(),
            vec![(42, 14), (41, 14), (43, 2)]
        );
        for invalid in 0..4 {
            let mut altered = good.clone();
            match invalid {
                0 => altered.pinyin = "wo jia chu yi fan".to_owned(),
                1 => altered.weight = 20.0,
                2 => altered.source_role = ime_lexicon::LexiconLayerRole::RecallOnly,
                _ => altered.weight = f32::NAN,
            }
            let mut choices = initial.clone();
            assert!(!model.reorder(&mut choices, &[altered], 14, 64));
            assert_eq!(choices[0].candidate.stable_id, 41);
        }
        let mut choices = initial.clone();
        assert!(!model.reorder(&mut choices, std::slice::from_ref(&good), 14, 1));
        choices[0].candidate.score_kind = ime_lexicon::CandidateScoreKind::LexiconFrequency;
        assert!(!model.reorder(&mut choices, &[good], 14, 64));

        let good = candidate(42, "我甲出一份", 22.2);
        let mut merged = base.clone();
        merged.weight = 30.0;
        merged.terms = vec!["我甲处".into(), "一份".into()];
        merged.term_pinyin = vec!["wo jia chu".into(), "yi fen".into()];
        let mut choices = vec![ProductDecodeCandidate {
            candidate: merged.clone(),
            consumed_input_bytes: 14,
        }];
        assert!(
            !model.reorder(&mut choices, std::slice::from_ref(&good), 14, 64),
            "do not invent an aligned baseline score"
        );
        assert!(
            model.reorder(&mut choices, &[base, good], 14, 64),
            "use the actual recalled path with matching boundaries"
        );
        assert_eq!(choices[0].candidate.stable_id, 42);
        assert_eq!(
            choices[1].candidate.weight, 30.0,
            "retain the original strongest baseline representation"
        );
    }
}
