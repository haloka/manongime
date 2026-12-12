//! Ranks pinyin next to explicit ASCII in the same composition (docs/114).
//!
//! The user types `jishiGB`: the pinyin `jishi` is decoded alone, but whichever candidate is
//! chosen will be followed by `GB`. The table, built by scripts/build-ascii-adjacency.py from the
//! simplified general training text, holds for each Latin token the pointwise mutual information
//! between the token and the Han character just before or after it, with Arabic digits and
//! Chinese numerals sharing one class (`16GB` teaches that 几十GB is likely). A whole-input
//! candidate on the first page whose boundary character is positively associated with the token
//! becomes the first when its character language model score after the editor context plus half
//! its association advantage beats the current first by a margin (weight and margin chosen on
//! held-out LCCC validation dialogs; docs/114). Without language scores the advantage alone must
//! clear a margin that grows down the page. Every other row keeps its order. ASCII ending the
//! converted prefix (`GB` then `neicun`) is used the same way with the character after the token.
use std::collections::HashMap;
use std::error::Error;
use std::path::Path;
use std::sync::OnceLock;

use crate::product_candidates::ProductDecodeCandidate;

const NUMERAL_CLASS: char = '#';
const NUMERALS: &str = "0123456789〇零一二三四五六七八九十百千万亿两几";
/// Matches the build script: unseen characters get ln(SMOOTHING / (occurrences + SMOOTHING)).
const SMOOTHING: f32 = 10.0;
/// Not having seen a rare character beside a token is weak evidence; floor that penalty.
const MIN_SCORE: f32 = -2.0;
const MIN_PROMOTED_SCORE: f32 = 1.0;
/// Joint rule: language log probability + ADJACENCY_WEIGHT * association, ahead by JOINT_MARGIN.
const ADJACENCY_WEIGHT: f32 = 0.5;
const JOINT_MARGIN: f32 = 0.5;
/// Without language scores: required advantage for the second row, growing with each lower row.
const BASE_MARGIN: f32 = 1.5;
const MARGIN_PER_ROW: f32 = 0.5;
const SEARCH_ROWS: usize = 5;
const MAX_TOKEN_BYTES: usize = 16;

/// Natural-log probability of a candidate text after the editor context and converted prefix,
/// or None when the model cannot judge it.
pub type LanguageScore<'a> = &'a mut dyn FnMut(&str) -> Option<f32>;

#[derive(Debug)]
struct TokenNeighbors {
    occurrences: u32,
    scores: HashMap<char, f32>,
}

impl TokenNeighbors {
    fn score(&self, character: char) -> f32 {
        let unit = if NUMERALS.contains(character) {
            NUMERAL_CLASS
        } else {
            character
        };
        self.scores
            .get(&unit)
            .copied()
            .unwrap_or_else(|| (SMOOTHING / (self.occurrences as f32 + SMOOTHING)).ln())
            .max(MIN_SCORE)
    }
}

#[derive(Debug, Default)]
struct AsciiAdjacency {
    before_token: HashMap<String, TokenNeighbors>,
    after_token: HashMap<String, TokenNeighbors>,
}

impl AsciiAdjacency {
    fn parse(input: &str) -> Result<Self, &'static str> {
        let mut table = Self::default();
        for line in input.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let fields = line.split('\t').collect::<Vec<_>>();
            let [key, side, occurrences, scores] = fields[..] else {
                return Err("invalid ASCII adjacency row");
            };
            if key.is_empty()
                || key.len() > MAX_TOKEN_BYTES
                || !key.bytes().all(|byte| byte.is_ascii_lowercase())
            {
                return Err("invalid ASCII adjacency token");
            }
            let occurrences = occurrences
                .parse::<u32>()
                .map_err(|_| "invalid ASCII adjacency occurrences")?;
            let mut parsed = HashMap::new();
            for item in scores.split(',') {
                let (character, score) = item
                    .split_once(':')
                    .ok_or("invalid ASCII adjacency score")?;
                let mut characters = character.chars();
                let (Some(character), None) = (characters.next(), characters.next()) else {
                    return Err("invalid ASCII adjacency character");
                };
                let score = score
                    .parse::<i32>()
                    .map_err(|_| "invalid ASCII adjacency score")?;
                parsed.insert(character, score as f32 / 100.0);
            }
            let neighbors = TokenNeighbors {
                occurrences,
                scores: parsed,
            };
            let previous = match side {
                "L" => table.before_token.insert(key.to_owned(), neighbors),
                "R" => table.after_token.insert(key.to_owned(), neighbors),
                _ => return Err("invalid ASCII adjacency side"),
            };
            if previous.is_some() {
                return Err("duplicate ASCII adjacency row");
            }
        }
        if table.before_token.is_empty() || table.after_token.is_empty() {
            return Err("empty ASCII adjacency table");
        }
        Ok(table)
    }

    fn promote(
        &self,
        converted_prefix: &str,
        right_context: &str,
        raw_input_bytes: usize,
        candidates: &mut [ProductDecodeCandidate],
        language: Option<LanguageScore<'_>>,
    ) -> bool {
        let before = leading_token(right_context).and_then(|token| self.before_token.get(&token));
        let after = trailing_token(converted_prefix).and_then(|token| self.after_token.get(&token));
        if before.is_none() && after.is_none() {
            return false;
        }
        // None: the row cannot be judged on every side that is present.
        let score = |choice: &ProductDecodeCandidate| -> Option<f32> {
            let mut total = 0.0;
            if let Some(neighbors) = before {
                if choice.consumed_input_bytes != raw_input_bytes {
                    return None;
                }
                total += neighbors.score(boundary(choice.candidate.term.chars().next_back())?);
            }
            if let Some(neighbors) = after {
                total += neighbors.score(boundary(choice.candidate.term.chars().next())?);
            }
            Some(total)
        };
        let rows = &candidates[..candidates.len().min(SEARCH_ROWS)];
        let Some(first) = rows.first() else {
            return false;
        };
        let first_score = score(first).unwrap_or(0.0);
        // (row, association advantage over the first) for positively associated rows only.
        let eligible = rows
            .iter()
            .enumerate()
            .skip(1)
            .filter_map(|(index, choice)| {
                score(choice)
                    .filter(|value| *value >= MIN_PROMOTED_SCORE)
                    .map(|value| (index, value - first_score))
            })
            .collect::<Vec<_>>();
        if eligible.is_empty() {
            return false;
        }
        let mut language = language;
        let mut language_score = |index: usize| {
            language
                .as_mut()
                .and_then(|score| score(&rows[index].candidate.term))
        };
        let first_language = language_score(0);
        // (row, how far its evidence clears the required margin)
        let promoted = eligible
            .into_iter()
            .filter_map(|(index, advantage)| {
                let clearance = match (first_language, language_score(index)) {
                    (Some(first), Some(this)) => {
                        this - first + ADJACENCY_WEIGHT * advantage - JOINT_MARGIN
                    }
                    _ => advantage - BASE_MARGIN - MARGIN_PER_ROW * (index - 1) as f32,
                };
                (clearance >= 0.0).then_some((index, clearance))
            })
            .max_by(|left, right| left.1.total_cmp(&right.1).then(right.0.cmp(&left.0)));
        let Some((index, _)) = promoted else {
            return false;
        };
        candidates[..=index].rotate_right(1);
        true
    }
}

/// Only Han rows are judged; Chinese numerals score as the numeral class. A row ending in an
/// Arabic digit (幺 typed as 1) is not a numeral the corpus counted before a unit.
fn boundary(character: Option<char>) -> Option<char> {
    character.filter(|character| is_han(*character))
}

fn is_han(character: char) -> bool {
    matches!(character as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF)
}

fn leading_token(text: &str) -> Option<String> {
    let token = text
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>();
    (!token.is_empty() && token.len() <= MAX_TOKEN_BYTES).then(|| token.to_ascii_lowercase())
}

fn trailing_token(text: &str) -> Option<String> {
    let start = text
        .char_indices()
        .rev()
        .take_while(|(_, character)| character.is_ascii_alphabetic())
        .last()
        .map(|(index, _)| index)?;
    let token = &text[start..];
    (token.len() <= MAX_TOKEN_BYTES).then(|| token.to_ascii_lowercase())
}

static PRODUCT_TABLE: OnceLock<AsciiAdjacency> = OnceLock::new();

fn load_from_path(path: &Path) -> Result<AsciiAdjacency, Box<dyn Error>> {
    let content = std::fs::read_to_string(path)
        .map_err(|error| format!("failed to read ASCII adjacency table {}: {error}", path.display()))?;
    AsciiAdjacency::parse(&content)
        .map_err(|error| format!("invalid ASCII adjacency table {}: {error}", path.display()).into())
}

pub fn initialize_from_path(path: &Path) -> Result<(), Box<dyn Error>> {
    let table = load_from_path(path)?;
    PRODUCT_TABLE
        .set(table)
        .map_err(|_| "ASCII adjacency table already initialized".into())
}

#[cfg(any(test, feature = "test-fixtures"))]
pub fn initialize_test_fixture() {
    let _ = PRODUCT_TABLE.get_or_init(|| {
        AsciiAdjacency::parse(
            "# test-fixture\ngb\tL\t782\t#:221,存:110\ng\tL\t1200\t#:210\nm\tL\t900\t#:195\nppt\tR\t270\t做:415\n",
        )
        .expect("valid test ASCII adjacency fixture")
    });
}

fn product_table() -> &'static AsciiAdjacency {
    PRODUCT_TABLE
        .get()
        .expect("ASCII adjacency table must be initialized from engine-current.json")
}

/// Pointwise mutual information between `left_char` and an immediately following ASCII `token_key`
/// (`before_token` / `L` table), or `None` when the table is not loaded, the token has no entry,
/// or `left_char` is not a Han character.
pub fn before_token_score(token_key: &str, left_char: char) -> Option<f32> {
    let table = PRODUCT_TABLE.get()?;
    let neighbors = table.before_token.get(token_key)?;
    Some(neighbors.score(boundary(Some(left_char))?))
}

/// Pointwise mutual information between an ASCII `token_key` and an immediately following
/// `right_char` (`after_token` / `R` table), or `None` when the table is not loaded, the token has
/// no entry, or `right_char` is not a Han character.
pub fn after_token_score(token_key: &str, right_char: char) -> Option<f32> {
    let table = PRODUCT_TABLE.get()?;
    let neighbors = table.after_token.get(token_key)?;
    Some(neighbors.score(boundary(Some(right_char))?))
}

/// Moves the best-associated first-page candidate to the top when the composition has explicit
/// ASCII right after the pinyin or right before it. Returns whether the first candidate changed.
/// `language` gives the natural-log probability of a candidate text after the editor context
/// and the converted prefix, or None when the model cannot judge it.
pub fn promote_ascii_neighbor(
    converted_prefix: &str,
    right_context: &str,
    raw_input_bytes: usize,
    candidates: &mut [ProductDecodeCandidate],
    language: Option<LanguageScore<'_>>,
) -> bool {
    product_table().promote(
        converted_prefix,
        right_context,
        raw_input_bytes,
        candidates,
        language,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stable_candidate_id;
    use ime_lexicon::{Candidate, CandidateScoreKind, DecodedLexicalCoverage, LexiconLayerRole};

    const FIXTURE_TABLE: &str = concat!(
        "# cnime-ascii-adjacency-v1\n",
        "gb\tL\t782\t#:221,存:110\n",
        "g\tL\t1200\t#:210,克:180\n",
        "m\tL\t900\t#:195,米:180\n",
        "ok\tL\t500\t的:12,了:5\n",
        "ppt\tR\t270\t做:415,的:58\n",
    );

    fn fixture_table() -> AsciiAdjacency {
        AsciiAdjacency::parse(FIXTURE_TABLE).expect("fixture ASCII adjacency table")
    }

    fn choice(term: &str, consumed_input_bytes: usize) -> ProductDecodeCandidate {
        ProductDecodeCandidate {
            candidate: Candidate {
                stable_id: stable_candidate_id(term, "test"),
                term: term.to_owned(),
                pinyin: "test".to_owned(),
                weight: 1.0,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: DecodedLexicalCoverage {
                    covered_syllables: 2,
                    total_syllables: 2,
                },
                terms: vec![term.to_owned()],
                term_pinyin: vec!["test".to_owned()],
            },
            consumed_input_bytes,
        }
    }

    #[test]
    fn arabic_digit_rows_are_not_promoted_as_numerals() {
        let table = fixture_table();
        let mut candidates = vec![choice("要", 3), choice("1", 3), choice("药", 3)];
        assert!(!table.promote("", "m", 3, &mut candidates, None));
        assert_eq!(terms(&candidates), ["要", "1", "药"]);
    }

    fn jishi() -> Vec<ProductDecodeCandidate> {
        ["及时", "即使", "既是", "几十", "技师"]
            .into_iter()
            .map(|term| choice(term, "jishi".len()))
            .chain([choice("几", "ji".len())])
            .collect()
    }

    fn terms(candidates: &[ProductDecodeCandidate]) -> Vec<&str> {
        candidates
            .iter()
            .map(|choice| choice.candidate.term.as_str())
            .collect()
    }

    #[test]
    fn loads_from_file_and_rejects_missing_or_corrupt_files() {
        let directory = std::env::temp_dir().join(format!(
            "cnime-ascii-adjacency-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let missing = directory.join("missing.tsv");
        assert!(load_from_path(&missing).is_err());

        let valid = directory.join("cnime-ascii-adjacency.tsv");
        std::fs::write(&valid, FIXTURE_TABLE).unwrap();
        assert!(load_from_path(&valid).is_ok());

        let corrupt = directory.join("corrupt.tsv");
        std::fs::write(&corrupt, "gb\tX\t10\t#:1\n").unwrap();
        assert!(load_from_path(&corrupt).is_err());
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn reported_jishi_gb_puts_the_numeral_first_and_keeps_the_other_rows() {
        let table = fixture_table();
        for right_context in ["GB", "G", "Gb"] {
            let mut candidates = jishi();
            assert!(
                table.promote("", right_context, "jishi".len(), &mut candidates, None),
                "{right_context}"
            );
            assert_eq!(
                terms(&candidates),
                ["几十", "及时", "即使", "既是", "技师", "几"]
            );
        }
    }

    #[test]
    fn the_language_model_and_the_association_decide_together() {
        let table = AsciiAdjacency::parse("gb\tL\t782\t#:221\nppt\tR\t270\t做:415\n").unwrap();
        // Screenshot context: 及时 and 几十 are about equally likely, GB decides.
        let mut level = |text: &str| Some(if text == "几十" { -11.24 } else { -11.52 });
        let mut candidates = jishi();
        assert!(table.promote("", "GB", 5, &mut candidates, Some(&mut level)));
        assert_eq!(terms(&candidates)[0], "几十");
        // A first candidate the language model strongly prefers keeps its place.
        let mut strong = |text: &str| Some(if text == "几十" { -11.24 } else { -7.0 });
        let mut candidates = jishi();
        assert!(!table.promote("", "GB", 5, &mut candidates, Some(&mut strong)));
        assert_eq!(terms(&candidates)[0], "及时");
        // Rows the model cannot judge fall back to the rank rule.
        let mut unknown = |_: &str| None;
        let mut candidates = jishi();
        assert!(table.promote("", "GB", 5, &mut candidates, Some(&mut unknown)));
    }

    #[test]
    fn plain_pinyin_and_unknown_or_neutral_ascii_keep_the_order() {
        let table = fixture_table();
        for (prefix, right_context) in [("", ""), ("", "QZXV"), ("中文", ""), ("", "OK")] {
            let mut candidates = jishi();
            assert!(
                !table.promote(prefix, right_context, "jishi".len(), &mut candidates, None),
                "{prefix:?} {right_context:?}"
            );
            assert_eq!(terms(&candidates)[0], "及时");
        }
    }

    #[test]
    fn a_prefix_row_is_never_promoted_for_the_trailing_ascii() {
        let table = fixture_table();
        let mut candidates = vec![
            choice("及时", "jishi".len()),
            choice("几", "ji".len()),
            choice("即使", "jishi".len()),
        ];
        assert!(!table.promote("", "GB", "jishi".len(), &mut candidates, None));
        assert_eq!(terms(&candidates), ["及时", "几", "即使"]);
    }

    #[test]
    fn rows_below_the_first_page_are_not_promoted() {
        let table = fixture_table();
        let mut candidates = ["及时", "即使", "既是", "技师", "极实", "几十"]
            .into_iter()
            .map(|term| choice(term, "jishi".len()))
            .collect::<Vec<_>>();
        assert!(!table.promote("", "GB", "jishi".len(), &mut candidates, None));
    }

    #[test]
    fn ascii_ending_the_converted_prefix_judges_the_first_character() {
        let table = AsciiAdjacency::parse(
            "kg\tL\t400\t#:355\nppt\tR\t270\t做:415,的:58\nppt\tL\t270\t做:526\n",
        )
        .unwrap();
        let mut candidates = vec![choice("作好了", 9), choice("做好了", 9)];
        assert!(table.promote("这个PPT", "", 9, &mut candidates, None));
        assert_eq!(terms(&candidates), ["做好了", "作好了"]);
        let mut unrelated = vec![choice("作好了", 9), choice("做好了", 9)];
        assert!(!table.promote("这个PPT了", "", 9, &mut unrelated, None));
    }

    #[test]
    fn malformed_tables_are_rejected() {
        for input in [
            "gb\tL\t10\n",
            "GB\tL\t10\t#:1\nx\tR\t1\t#:1\n",
            "gb\tX\t10\t#:1\n",
            "gb\tL\t10\t#1\n",
            "gb\tL\t10\t#:1\n",
        ] {
            assert!(AsciiAdjacency::parse(input).is_err(), "{input:?}");
        }
    }
}
