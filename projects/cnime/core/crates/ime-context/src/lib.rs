//! Bounded, text-only context normalization shared by CNIME rankers.
//!
//! The extractor never persists input and does not decide candidate order. It turns the already
//! authorized in-memory context window into a versioned representation that downstream statistical
//! and shadow models can evaluate consistently.

pub mod structured;
pub use structured::{
    AntiTriggerGuard, SlotSide, StructuredBoundaryExtractor, StructuredContextSlots, StructuredSlot,
};

pub const CONTEXT_FEATURE_SCHEMA_V2: &str = "cnime-context-features-v2";
pub const MAX_CONTEXT_FEATURE_CHARS: usize = 128;
pub const MAX_CONTEXT_UNITS: usize = 64;
pub const MAX_RECENCY_CONTEXT_CHARS: usize = 512;
pub const MAX_SEMANTIC_CONTEXT_TOKENS: usize = 8;

const SENTENCE_BOUNDARIES: &[char] = &['。', '！', '？', '；', '!', '?', ';', '\n', '\r'];
const ASCII_TOKEN: &str = "<ascii>";
const NUMBER_TOKEN: &str = "<num>";
const ALNUM_TOKEN: &str = "<alnum>";

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ContextFeaturesV2 {
    source_chars: usize,
    recent_clause_chars: usize,
    normalized_clause: String,
    previous_clause: String,
    units: Vec<String>,
    ascii_runs: usize,
    numeric_runs: usize,
    sentence_boundary_found: bool,
}

impl ContextFeaturesV2 {
    #[must_use]
    pub fn extract(value: &str) -> Self {
        let bounded = tail_chars(value, MAX_CONTEXT_FEATURE_CHARS);
        let source_chars = bounded.chars().count();
        let (clause, sentence_boundary_found) = recent_clause(&bounded);
        let previous_clause = preceding_clause(&bounded);
        let recent_clause_chars = clause.chars().count();
        let mut normalized = String::new();
        let mut units = Vec::<String>::new();
        let mut ascii_run = String::new();
        let mut ascii_runs = 0_usize;
        let mut numeric_runs = 0_usize;

        let flush_ascii = |run: &mut String,
                           normalized: &mut String,
                           units: &mut Vec<String>,
                           ascii_runs: &mut usize,
                           numeric_runs: &mut usize| {
            if run.is_empty() {
                return;
            }
            let token = if run.bytes().all(|byte| byte.is_ascii_digit()) {
                *numeric_runs = numeric_runs.saturating_add(1);
                NUMBER_TOKEN
            } else if run.bytes().all(|byte| byte.is_ascii_alphabetic()) {
                *ascii_runs = ascii_runs.saturating_add(1);
                ASCII_TOKEN
            } else {
                *ascii_runs = ascii_runs.saturating_add(1);
                ALNUM_TOKEN
            };
            push_separator(normalized);
            normalized.push_str(token);
            push_unit(units, token.to_owned());
            run.clear();
        };

        for character in clause.chars() {
            if character.is_ascii_alphanumeric() {
                ascii_run.push(character.to_ascii_lowercase());
                continue;
            }
            flush_ascii(
                &mut ascii_run,
                &mut normalized,
                &mut units,
                &mut ascii_runs,
                &mut numeric_runs,
            );
            if character.is_whitespace()
                || character.is_ascii_punctuation()
                || is_cjk_punctuation(character)
            {
                push_separator(&mut normalized);
                continue;
            }
            normalized.push(character);
            push_unit(&mut units, character.to_string());
        }
        flush_ascii(
            &mut ascii_run,
            &mut normalized,
            &mut units,
            &mut ascii_runs,
            &mut numeric_runs,
        );

        Self {
            source_chars,
            recent_clause_chars,
            normalized_clause: normalized.trim().to_owned(),
            previous_clause,
            units,
            ascii_runs,
            numeric_runs,
            sentence_boundary_found,
        }
    }

    #[must_use]
    pub const fn schema(&self) -> &'static str {
        CONTEXT_FEATURE_SCHEMA_V2
    }

    #[must_use]
    pub const fn source_chars(&self) -> usize {
        self.source_chars
    }

    #[must_use]
    pub const fn recent_clause_chars(&self) -> usize {
        self.recent_clause_chars
    }

    #[must_use]
    pub fn normalized_clause(&self) -> &str {
        &self.normalized_clause
    }

    #[must_use]
    pub fn previous_clause(&self) -> &str {
        &self.previous_clause
    }

    /// The existing production features keep their current-clause semantics.
    /// Shadow models can evaluate the previous sentence without making punctuation
    /// silently turn a nonempty document into an empty model context.
    #[must_use]
    pub fn shadow_context(&self) -> String {
        if self.previous_clause.is_empty() {
            return self.normalized_clause.clone();
        }
        tail_chars(
            &format!("{}。{}", self.previous_clause, self.normalized_clause),
            MAX_CONTEXT_FEATURE_CHARS,
        )
    }

    #[must_use]
    pub fn units(&self) -> &[String] {
        &self.units
    }

    #[must_use]
    pub const fn ascii_runs(&self) -> usize {
        self.ascii_runs
    }

    #[must_use]
    pub const fn numeric_runs(&self) -> usize {
        self.numeric_runs
    }

    #[must_use]
    pub const fn sentence_boundary_found(&self) -> bool {
        self.sentence_boundary_found
    }

    #[must_use]
    pub fn unit_suffixes(&self) -> Vec<String> {
        [1_usize, 2, 3, 4, 6, 8, 12, 16, 24, 32]
            .into_iter()
            .filter(|length| self.units.len() >= *length)
            .map(|length| self.units[self.units.len() - length..].join("\u{1f}"))
            .collect()
    }
}

#[must_use]
pub fn surface_recency_distance(context: &str, candidate: &str) -> Option<usize> {
    if candidate.chars().count() < 2 || candidate.chars().any(char::is_control) {
        return None;
    }
    let bounded = tail_chars(context, MAX_RECENCY_CONTEXT_CHARS);
    let byte_index = bounded.rfind(candidate)?;
    Some(bounded[byte_index + candidate.len()..].chars().count())
}

#[must_use]
pub fn semantic_token_suffixes(tokens: &[String]) -> Vec<String> {
    let normalized = tokens
        .iter()
        .filter_map(|token| normalize_semantic_token(token))
        .rev()
        .take(MAX_SEMANTIC_CONTEXT_TOKENS)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>();
    [2_usize, 3, 4]
        .into_iter()
        .filter(|length| normalized.len() >= *length)
        .map(|length| normalized[normalized.len() - length..].join("\u{1f}"))
        .collect()
}

fn normalize_semantic_token(token: &str) -> Option<String> {
    let token = token.trim();
    if token.is_empty() || token.chars().any(char::is_control) {
        return None;
    }
    if token.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(NUMBER_TOKEN.to_owned());
    }
    if token.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return Some(ASCII_TOKEN.to_owned());
    }
    if token.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Some(ALNUM_TOKEN.to_owned());
    }
    let normalized = ContextFeaturesV2::extract(token).normalized_clause;
    (!normalized.is_empty()).then_some(normalized)
}

fn recent_clause(value: &str) -> (String, bool) {
    let characters = value.chars().collect::<Vec<_>>();
    let boundary = characters
        .iter()
        .rposition(|character| SENTENCE_BOUNDARIES.contains(character));
    let start = boundary.map_or(0, |index| index.saturating_add(1));
    (
        characters[start..]
            .iter()
            .collect::<String>()
            .trim()
            .to_owned(),
        boundary.is_some(),
    )
}

fn preceding_clause(value: &str) -> String {
    let Some((end, _)) = value
        .char_indices()
        .rev()
        .find(|(_, character)| SENTENCE_BOUNDARIES.contains(character))
    else {
        return String::new();
    };
    let previous = value[..end].trim_end_matches(|character: char| {
        character.is_whitespace() || SENTENCE_BOUNDARIES.contains(&character)
    });
    recent_clause(previous).0
}

fn tail_chars(value: &str, maximum: usize) -> String {
    let characters = value.chars().collect::<Vec<_>>();
    characters[characters.len().saturating_sub(maximum)..]
        .iter()
        .collect()
}

fn push_separator(value: &mut String) {
    if !value.is_empty() && !value.ends_with(' ') {
        value.push(' ');
    }
}

fn push_unit(units: &mut Vec<String>, value: String) {
    if units.len() == MAX_CONTEXT_UNITS {
        units.remove(0);
    }
    units.push(value);
}

fn is_cjk_punctuation(character: char) -> bool {
    matches!(
        character,
        '，' | '、' | '：' | '“' | '”' | '‘' | '’' | '（' | '）' | '【' | '】' | '《' | '》'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_recent_clause_and_normalizes_ascii_runs() {
        let features = ContextFeaturesV2::extract("前句。总是无法用默认的Top1，");
        assert_eq!(features.schema(), CONTEXT_FEATURE_SCHEMA_V2);
        assert_eq!(features.normalized_clause(), "总是无法用默认的 <alnum>");
        assert_eq!(features.ascii_runs(), 1);
        assert_eq!(features.numeric_runs(), 0);
        assert!(features.sentence_boundary_found());
        assert!(features.units().ends_with(&["<alnum>".to_owned()]));
    }

    #[test]
    fn distinguishes_ascii_and_numeric_runs_without_retaining_values() {
        let features = ContextFeaturesV2::extract("模型 GPT 2026 test42");
        assert_eq!(features.normalized_clause(), "模型 <ascii> <num> <alnum>");
        assert_eq!(features.ascii_runs(), 2);
        assert_eq!(features.numeric_runs(), 1);
        assert!(!features.normalized_clause().contains("GPT"));
        assert!(!features.normalized_clause().contains("2026"));
    }

    #[test]
    fn bounds_context_and_unit_suffixes() {
        let features = ContextFeaturesV2::extract(&"测".repeat(256));
        assert_eq!(features.source_chars(), MAX_CONTEXT_FEATURE_CHARS);
        assert_eq!(features.units().len(), MAX_CONTEXT_UNITS);
        assert_eq!(
            features
                .unit_suffixes()
                .last()
                .unwrap()
                .split('\u{1f}')
                .count(),
            32
        );
    }

    #[test]
    fn surface_recency_is_bounded_and_prefers_the_latest_occurrence() {
        let context = format!(
            "{}分词模型之前。现在再次讨论分词模型，然后输入",
            "旧".repeat(600)
        );
        let distance = surface_recency_distance(&context, "分词模型").unwrap();
        assert_eq!(distance, "，然后输入".chars().count());
        assert_eq!(surface_recency_distance(&context, "粉刺模型"), None);
        assert_eq!(surface_recency_distance(&context, "分"), None);
    }

    #[test]
    fn semantic_suffixes_share_normalized_local_meaning() {
        let first = ["这种", "方案", "的", "Top1"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let similar = ["这个", "方案", "的", "GPT4"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let first_suffixes = semantic_token_suffixes(&first);
        let similar_suffixes = semantic_token_suffixes(&similar);
        assert_eq!(first_suffixes[0], "的\u{1f}<alnum>");
        assert_eq!(first_suffixes[0], similar_suffixes[0]);
        assert_ne!(first_suffixes.last(), similar_suffixes.last());
    }
    #[test]
    fn shadow_retains_previous_sentence_after_question_without_changing_current_features() {
        let context = ContextFeaturesV2::extract("更早的事。输入法的问题怎么办？");
        assert!(context.normalized_clause().is_empty());
        assert!(context.units().is_empty());
        assert_eq!(context.previous_clause(), "输入法的问题怎么办");
        assert_eq!(context.shadow_context(), "输入法的问题怎么办。");
        let next = ContextFeaturesV2::extract("更早的事。输入法的问题怎么办？请帮忙");
        assert_eq!(next.normalized_clause(), "请帮忙");
        assert_eq!(next.shadow_context(), "输入法的问题怎么办。请帮忙");
    }

    #[test]
    fn shadow_previous_sentence_is_bounded_and_skips_empty_punctuation() {
        let context = ContextFeaturesV2::extract(&format!("{}？！\n", "旧".repeat(600)));
        assert!(context.shadow_context().chars().count() <= MAX_CONTEXT_FEATURE_CHARS);
        assert!(!context.previous_clause().is_empty());
        assert!(ContextFeaturesV2::extract("").shadow_context().is_empty());
        assert!(
            ContextFeaturesV2::extract("新输入")
                .previous_clause()
                .is_empty()
        );
    }
}
