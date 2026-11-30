use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::io;
use std::path::Path;
use std::sync::OnceLock;

use super::*;

const MAX_TOKEN_MATCHES: usize = 4;
const MIN_CHINESE_ISLAND_SYLLABLES: usize = 2;
const MIXED_ISLAND_TOP_K: usize = 4;
const MIXED_ISLAND_BEAM_WIDTH: usize = 16;
/// Full-pinyin readings of the whole input consulted for syllable boundaries.
const MAX_RAW_READINGS: usize = 16;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum EnglishTokenTier {
    Core,
    Technical,
    Strong,
}

impl EnglishTokenTier {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "core" => Some(Self::Core),
            "technical" => Some(Self::Technical),
            "strong" => Some(Self::Strong),
            _ => None,
        }
    }

    const fn minimum_key_bytes(self) -> usize {
        match self {
            Self::Strong => 2,
            Self::Technical => 3,
            Self::Core => 4,
        }
    }

    const fn default_insert_index(self) -> usize {
        match self {
            Self::Strong => 0,
            Self::Technical => 1,
            Self::Core => 3,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct EnglishToken {
    key: String,
    surface: String,
    tier: EnglishTokenTier,
    priority: u16,
}

#[derive(Debug)]
struct EnglishTokenLexicon {
    by_key: BTreeMap<String, Vec<EnglishToken>>,
    maximum_key_bytes: usize,
}

#[derive(Debug)]
struct EnglishTokenAssociations {
    by_key: BTreeMap<String, Vec<(String, u16)>>,
}

impl EnglishTokenAssociations {
    fn parse(input: &str) -> Result<Self, &'static str> {
        let mut by_key = BTreeMap::<String, Vec<(String, u16)>>::new();
        for line in input.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let fields = line.split('\t').collect::<Vec<_>>();
            if fields.len() != 3
                || !fields[0].bytes().all(|byte| byte.is_ascii_lowercase())
                || fields[1].chars().count() < 2
                || !fields[1].chars().all(is_cjk)
            {
                return Err("invalid English token association row");
            }
            let rank = fields[2]
                .parse::<u16>()
                .map_err(|_| "invalid English token association rank")?;
            by_key
                .entry(fields[0].to_owned())
                .or_default()
                .push((fields[1].to_owned(), rank));
        }
        if by_key.is_empty() {
            return Err("empty English token associations");
        }
        for values in by_key.values_mut() {
            values.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| left.0.cmp(&right.0)));
            values.dedup_by(|left, right| left.0 == right.0);
        }
        Ok(Self { by_key })
    }

    fn candidate_score(&self, key: &str, candidate: &str) -> u32 {
        let candidate_characters = candidate.chars().count();
        if candidate_characters < 2 {
            return 0;
        }
        self.by_key.get(key).map_or(0, |phrases| {
            phrases
                .iter()
                .map(|(phrase, rank)| {
                    let rank_penalty = u32::from(*rank).min(99);
                    if phrase == candidate {
                        400_u32.saturating_sub(rank_penalty)
                    } else if phrase.contains(candidate) {
                        300_u32
                            .saturating_add(candidate_characters as u32)
                            .saturating_sub(rank_penalty)
                    } else if candidate.contains(phrase) {
                        200_u32
                            .saturating_add(phrase.chars().count() as u32)
                            .saturating_sub(rank_penalty)
                    } else {
                        0
                    }
                })
                .max()
                .unwrap_or(0)
        })
    }
}

impl EnglishTokenLexicon {
    fn parse(input: &str) -> Result<Self, &'static str> {
        let mut by_key = BTreeMap::<String, Vec<EnglishToken>>::new();
        let mut maximum_key_bytes = 0;
        for line in input.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let fields = line.split('\t').collect::<Vec<_>>();
            if fields.len() != 5
                || !(2..=32).contains(&fields[0].len())
                || !fields[0].bytes().all(|byte| byte.is_ascii_lowercase())
                || fields[1].is_empty()
                || fields[1].chars().any(char::is_control)
            {
                return Err("invalid English token row");
            }
            let tier = EnglishTokenTier::parse(fields[2]).ok_or("invalid English token tier")?;
            let priority = fields[3]
                .parse::<u16>()
                .map_err(|_| "invalid English token priority")?;
            let token = EnglishToken {
                key: fields[0].to_owned(),
                surface: fields[1].to_owned(),
                tier,
                priority,
            };
            maximum_key_bytes = maximum_key_bytes.max(token.key.len());
            let values = by_key.entry(token.key.clone()).or_default();
            if values
                .iter()
                .any(|current| current.surface == token.surface)
            {
                return Err("duplicate English token surface");
            }
            values.push(token);
        }
        if by_key.is_empty() {
            return Err("empty English token lexicon");
        }
        for values in by_key.values_mut() {
            values.sort_by(|left, right| {
                right
                    .priority
                    .cmp(&left.priority)
                    .then_with(|| right.tier.cmp(&left.tier))
                    .then_with(|| left.surface.cmp(&right.surface))
            });
        }
        Ok(Self {
            by_key,
            maximum_key_bytes,
        })
    }

    fn tokens(&self, key: &str) -> &[EnglishToken] {
        self.by_key.get(key).map_or(&[], Vec::as_slice)
    }
}

#[derive(Clone, Debug)]
struct TokenMatch {
    start: usize,
    end: usize,
    token: EnglishToken,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub(super) struct MixedEnglishMerge {
    pub generated: usize,
    pub inserted: usize,
    pub promoted_top1: bool,
}

#[derive(Clone, Debug)]
struct GeneratedMixedCandidate {
    choice: ProductDecodeCandidate,
    token: EnglishToken,
    context_repeated: bool,
    token_start: usize,
    token_end: usize,
}

static PRODUCT_TOKENS: OnceLock<EnglishTokenLexicon> = OnceLock::new();
static PRODUCT_ASSOCIATIONS: OnceLock<EnglishTokenAssociations> = OnceLock::new();

fn load_tokens_from_path(path: &Path) -> Result<EnglishTokenLexicon, Box<dyn Error>> {
    let content = std::fs::read_to_string(path)
        .map_err(|error| format!("failed to read English token lexicon {}: {error}", path.display()))?;
    EnglishTokenLexicon::parse(&content)
        .map_err(|error| format!("invalid English token lexicon {}: {error}", path.display()).into())
}

fn load_associations_from_path(path: &Path) -> Result<EnglishTokenAssociations, Box<dyn Error>> {
    let content = std::fs::read_to_string(path).map_err(|error| {
        format!(
            "failed to read English token associations {}: {error}",
            path.display()
        )
    })?;
    EnglishTokenAssociations::parse(&content).map_err(|error| {
        format!(
            "invalid English token associations {}: {error}",
            path.display()
        )
        .into()
    })
}

pub(super) fn initialize_from_paths(
    tokens_path: &Path,
    associations_path: &Path,
) -> Result<(), Box<dyn Error>> {
    let tokens = load_tokens_from_path(tokens_path)?;
    let associations = load_associations_from_path(associations_path)?;
    PRODUCT_TOKENS
        .set(tokens)
        .map_err(|_| "English token lexicon already initialized")?;
    PRODUCT_ASSOCIATIONS
        .set(associations)
        .map_err(|_| "English token associations already initialized")?;
    Ok(())
}

#[cfg(test)]
pub(super) fn initialize_test_fixture() {
    let _ = PRODUCT_TOKENS.get_or_init(|| {
        EnglishTokenLexicon::parse(
            "ai\tAI\tstrong\t100\tpolicy\napi\tAPI\tstrong\t98\tpolicy\nmodel\tmodel\tcore\t30\tcore\n",
        )
        .expect("valid test English tokens fixture")
    });
    let _ = PRODUCT_ASSOCIATIONS.get_or_init(|| {
        EnglishTokenAssociations::parse("api\t应用程序接口\t1\nai\t人工智能\t1\n")
            .expect("valid test English associations fixture")
    });
}

fn product_tokens() -> &'static EnglishTokenLexicon {
    PRODUCT_TOKENS
        .get()
        .expect("English token lexicon must be initialized from engine-current.json")
}

/// Whether the whole input is an English word of the product's token list (rust, test, json,
/// react…): its letters are not pinyin initials, so it is not read as a mixed abbreviation
/// (docs/155 review).
pub(super) fn is_english_word(raw: &str) -> bool {
    product_tokens()
        .tokens(raw)
        .iter()
        .any(|token| raw.len() >= token.tier.minimum_key_bytes())
}

/// Scoped to one Decode and its borrowed lexicon. Results cannot outlive a key,
/// context or engine change. Associations remain part of each island key.
pub(super) struct MixedEnglishRequest<'a> {
    lexicon: &'a Lexicon,
    exact: BTreeMap<String, bool>,
    islands: BTreeMap<(String, Option<String>), Option<Candidate>>,
    generated: Vec<(String, String, Vec<GeneratedMixedCandidate>)>,
    readings: Option<(String, Option<Vec<BTreeSet<usize>>>)>,
}
impl<'a> MixedEnglishRequest<'a> {
    pub(super) fn new(lexicon: &'a Lexicon) -> Self {
        Self {
            lexicon,
            exact: BTreeMap::new(),
            islands: BTreeMap::new(),
            generated: Vec::new(),
            readings: None,
        }
    }
    /// Syllable boundaries (byte offsets) of up to `MAX_RAW_READINGS` full-pinyin readings of the
    /// whole input, or None when the input cannot be read as Chinese pinyin at all.
    fn readings(&mut self, raw: &str) -> io::Result<Option<Vec<BTreeSet<usize>>>> {
        if let Some((cached, value)) = &self.readings
            && cached == raw
        {
            return Ok(value.clone());
        }
        let paths = match self.lexicon.segment(raw, MAX_RAW_READINGS) {
            Ok(paths) => paths,
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => Vec::new(),
            Err(error) => return Err(error),
        };
        let boundaries = paths
            .iter()
            .filter_map(|path| {
                let mut end = 0;
                let mut boundaries = BTreeSet::from([0]);
                for syllable in path {
                    end += syllable.len();
                    boundaries.insert(end);
                }
                (end == raw.len()).then_some(boundaries)
            })
            .collect::<Vec<_>>();
        let value = (!boundaries.is_empty()).then_some(boundaries);
        self.readings = Some((raw.to_owned(), value.clone()));
        Ok(value)
    }
    fn exact(&mut self, raw: &str) -> io::Result<bool> {
        if let Some(value) = self.exact.get(raw) {
            return Ok(*value);
        }
        let value = is_exact_pinyin_island(self.lexicon, raw)?;
        if self.exact.len() < 32 {
            self.exact.insert(raw.to_owned(), value);
        }
        Ok(value)
    }
    fn island(
        &mut self,
        raw: &str,
        association: Option<(&EnglishTokenAssociations, &str)>,
    ) -> io::Result<Option<Candidate>> {
        let key = (raw.to_owned(), association.map(|(_, key)| key.to_owned()));
        if let Some(value) = self.islands.get(&key) {
            return Ok(value.clone());
        }
        let value = resolve_chinese_island(self.lexicon, raw, association)?;
        if self.islands.len() < 32 {
            self.islands.insert(key, value.clone());
        }
        Ok(value)
    }
    pub(super) fn merge(
        &mut self,
        raw: &str,
        context: &str,
        limit: usize,
        candidates: &mut Vec<ProductDecodeCandidate>,
    ) -> io::Result<MixedEnglishMerge> {
        if raw.len() < 8 || !raw.bytes().all(|byte| byte.is_ascii_lowercase()) {
            return Ok(MixedEnglishMerge::default());
        }
        let tokens = PRODUCT_TOKENS.get().ok_or_else(|| {
            io::Error::other("English token lexicon was not loaded from engine-current.json")
        })?;
        let associations = PRODUCT_ASSOCIATIONS.get().ok_or_else(|| {
            io::Error::other("English token associations were not loaded from engine-current.json")
        })?;
        merge_mixed_english_cached(tokens, associations, self, raw, context, limit, candidates)
    }
}

#[cfg(test)]
fn merge_mixed_english_candidates(
    tokens: &EnglishTokenLexicon,
    associations: &EnglishTokenAssociations,
    lexicon: &Lexicon,
    raw_input: &str,
    immediate_context: &str,
    product_limit: usize,
    candidates: &mut Vec<ProductDecodeCandidate>,
) -> io::Result<MixedEnglishMerge> {
    let mut request = MixedEnglishRequest::new(lexicon);
    merge_mixed_english_cached(
        tokens,
        associations,
        &mut request,
        raw_input,
        immediate_context,
        product_limit,
        candidates,
    )
}

fn merge_mixed_english_cached(
    tokens: &EnglishTokenLexicon,
    associations: &EnglishTokenAssociations,
    request: &mut MixedEnglishRequest<'_>,
    raw_input: &str,
    immediate_context: &str,
    product_limit: usize,
    candidates: &mut Vec<ProductDecodeCandidate>,
) -> io::Result<MixedEnglishMerge> {
    if product_limit == 0
        || raw_input.len() < 8
        || !raw_input.bytes().all(|byte| byte.is_ascii_lowercase())
    {
        return Ok(MixedEnglishMerge::default());
    }
    let original_top1 = candidates.first().map(|choice| choice.candidate.stable_id);
    let mut generated = if let Some((_, _, value)) = request
        .generated
        .iter()
        .find(|(raw, context, _)| raw == raw_input && context == immediate_context)
    {
        value.clone()
    } else {
        let value = generate_mixed_english_candidates(
            tokens,
            associations,
            request,
            raw_input,
            immediate_context,
        )?;
        if request.generated.len() < 4 {
            request.generated.push((
                raw_input.to_owned(),
                immediate_context.to_owned(),
                value.clone(),
            ));
        }
        value
    };
    let generated_count = generated.len();
    generated.sort_by(|left, right| {
        right
            .context_repeated
            .cmp(&left.context_repeated)
            .then_with(|| right.token.tier.cmp(&left.token.tier))
            .then_with(|| right.token.priority.cmp(&left.token.priority))
            .then_with(|| left.choice.candidate.term.cmp(&right.choice.candidate.term))
    });

    let mut inserted = 0;
    let mut insertion_offsets = BTreeMap::<usize, usize>::new();
    // Segment the whole input only when an uncorroborated token needs judging.
    let readings = if generated
        .iter()
        .any(|generated| !generated.context_repeated)
    {
        request.readings(raw_input)?
    } else {
        None
    };
    for generated in generated {
        if candidates.iter().any(|current| {
            current.candidate.stable_id == generated.choice.candidate.stable_id
                || current.candidate.term == generated.choice.candidate.term
        }) {
            continue;
        }
        // When the whole input already reads as Chinese pinyin and the editor context does not
        // contain the token, the letters are most likely Chinese. Only a policy token that falls
        // on syllable boundaries of such a reading may compete (进入AI时代, 使用API接口); a token
        // cutting a syllable (评估OS后记 for pingguoshouji, 老板先GBA这个消息) and a dictionary or
        // technical word are coincidences of letters and are not offered (docs/115). Input that
        // cannot be read as Chinese (ufo, wifi, vip) keeps its English recall.
        if !generated.context_repeated
            && let Some(readings) = readings.as_ref()
        {
            let aligned = readings.iter().any(|boundaries| {
                boundaries.contains(&generated.token_start)
                    && boundaries.contains(&generated.token_end)
            });
            if generated.token.tier != EnglishTokenTier::Strong || !aligned {
                continue;
            }
        }
        let base_index = if generated.context_repeated {
            0
        } else {
            generated.token.tier.default_insert_index()
        };
        let offset = insertion_offsets.entry(base_index).or_default();
        let index = base_index.saturating_add(*offset).min(candidates.len());
        candidates.insert(index, generated.choice);
        *offset = offset.saturating_add(1);
        inserted += 1;
    }
    candidates.truncate(product_limit);
    Ok(MixedEnglishMerge {
        generated: generated_count,
        inserted,
        promoted_top1: candidates.first().map(|choice| choice.candidate.stable_id) != original_top1,
    })
}

fn generate_mixed_english_candidates(
    tokens: &EnglishTokenLexicon,
    associations: &EnglishTokenAssociations,
    request: &mut MixedEnglishRequest<'_>,
    raw_input: &str,
    immediate_context: &str,
) -> io::Result<Vec<GeneratedMixedCandidate>> {
    let matches = token_matches(tokens, raw_input, immediate_context);
    let mut generated = Vec::<GeneratedMixedCandidate>::new();
    let mut surfaces = BTreeSet::<String>::new();
    for matched in matches {
        let left_raw = &raw_input[..matched.start];
        let right_raw = &raw_input[matched.end..];
        if !request.exact(left_raw)? || !request.exact(right_raw)? {
            continue;
        }
        let Some(left) = request.island(left_raw, None)? else {
            continue;
        };
        let Some(right) =
            request.island(right_raw, Some((associations, matched.token.key.as_str())))?
        else {
            continue;
        };
        if matched.token.tier == EnglishTokenTier::Strong
            && matched.token.key.len() <= 3
            && (left.terms.len() != 1 || right.terms.len() != 1)
        {
            continue;
        }
        let surface = format!("{}{}{}", left.term, matched.token.surface, right.term);
        if !surfaces.insert(surface.clone()) {
            continue;
        }
        let stable_reading = format!(
            "mixed:{}:{}-{}:{}",
            raw_input, matched.start, matched.end, matched.token.key
        );
        let left_syllables = left.pinyin.split_ascii_whitespace().count();
        let right_syllables = right.pinyin.split_ascii_whitespace().count();
        let covered_syllables = left
            .lexical_coverage
            .covered_syllables
            .saturating_add(right.lexical_coverage.covered_syllables);
        let total_syllables = left_syllables
            .saturating_add(right_syllables)
            .saturating_add(1);
        let weight = left.weight.max(1.0).ln()
            + right.weight.max(1.0).ln()
            + f32::from(matched.token.priority) / 10.0;
        let candidate = Candidate {
            stable_id: stable_candidate_id(&surface, &stable_reading),
            term: surface,
            pinyin: stable_reading,
            weight,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::RecallOnly,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables,
                total_syllables,
            },
            terms: vec![left.term, matched.token.surface.clone(), right.term],
            term_pinyin: vec![
                left.pinyin,
                format!("<ascii:{}>", matched.token.key),
                right.pinyin,
            ],
        };
        generated.push(GeneratedMixedCandidate {
            choice: ProductDecodeCandidate {
                candidate,
                consumed_input_bytes: raw_input.len(),
            },
            context_repeated: context_contains_ascii_token(immediate_context, &matched.token.key),
            token_start: matched.start,
            token_end: matched.end,
            token: matched.token,
        });
        if generated.len() >= 2
            || generated
                .last()
                .is_some_and(|candidate| candidate.token.tier == EnglishTokenTier::Strong)
        {
            break;
        }
    }
    Ok(generated)
}

fn token_matches(
    tokens: &EnglishTokenLexicon,
    raw_input: &str,
    immediate_context: &str,
) -> Vec<TokenMatch> {
    let mut matches = Vec::<TokenMatch>::new();
    for start in 2..raw_input.len().saturating_sub(2) {
        let maximum_end = raw_input
            .len()
            .saturating_sub(2)
            .min(start.saturating_add(tokens.maximum_key_bytes));
        for end in start.saturating_add(2)..=maximum_end {
            for token in tokens.tokens(&raw_input[start..end]) {
                if token.key.len() < token.tier.minimum_key_bytes() {
                    continue;
                }
                let context_repeated = context_contains_ascii_token(immediate_context, &token.key);
                let general_structural_recall = token.key.len() >= 5
                    && raw_input.len() >= 14
                    && start >= 4
                    && raw_input.len().saturating_sub(end) >= 4;
                if (token.tier == EnglishTokenTier::Core
                    && !context_repeated
                    && !general_structural_recall)
                    || (token.tier == EnglishTokenTier::Technical
                        && token.priority < 70
                        && !context_repeated)
                        && !general_structural_recall
                {
                    continue;
                }
                matches.push(TokenMatch {
                    start,
                    end,
                    token: token.clone(),
                });
            }
        }
    }
    matches.sort_by(|left, right| {
        right
            .token
            .priority
            .cmp(&left.token.priority)
            .then_with(|| right.token.tier.cmp(&left.token.tier))
            .then_with(|| (right.end - right.start).cmp(&(left.end - left.start)))
            .then_with(|| left.start.cmp(&right.start))
            .then_with(|| left.token.surface.cmp(&right.token.surface))
    });
    matches.truncate(MAX_TOKEN_MATCHES);
    matches
}

fn is_exact_pinyin_island(lexicon: &Lexicon, raw: &str) -> io::Result<bool> {
    match lexicon.segment(raw, 1) {
        Ok(paths) => Ok(!paths.is_empty()),
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => Ok(false),
        Err(error) => Err(error),
    }
}

fn resolve_chinese_island(
    lexicon: &Lexicon,
    raw: &str,
    association: Option<(&EnglishTokenAssociations, &str)>,
) -> io::Result<Option<Candidate>> {
    let mut decoder = IncrementalDecoder::default();
    let Some(resolution) = decoder.resolve_with_policy(
        lexicon,
        raw,
        MIXED_ISLAND_TOP_K,
        MIXED_ISLAND_BEAM_WIDTH,
        TolerancePolicy::default(),
    )?
    else {
        return Ok(None);
    };
    if resolution.consumed_input_bytes != raw.len()
        || resolution.correction_count != 0
        || resolution.kind == CandidateResolutionKind::Completion
    {
        return Ok(None);
    }
    let mut coherent = resolution
        .candidates
        .into_iter()
        .filter(|candidate| {
            let total = candidate.pinyin.split_ascii_whitespace().count();
            total >= MIN_CHINESE_ISLAND_SYLLABLES
                && candidate.source_role.is_trusted()
                && candidate.term.chars().all(is_cjk)
                && candidate_reading_matches_raw_pinyin(candidate, raw)
                && candidate
                    .lexical_coverage
                    .covered_syllables
                    .saturating_mul(3)
                    >= candidate.lexical_coverage.total_syllables.saturating_mul(2)
        })
        .collect::<Vec<_>>();
    if let Some((associations, key)) = association {
        coherent.sort_by(|left, right| {
            associations
                .candidate_score(key, &right.term)
                .cmp(&associations.candidate_score(key, &left.term))
        });
    }
    Ok(coherent.into_iter().next())
}

fn context_contains_ascii_token(context: &str, expected: &str) -> bool {
    let mut token = String::new();
    for character in context.chars().chain(std::iter::once(' ')) {
        if character.is_ascii_alphanumeric() {
            token.push(character.to_ascii_lowercase());
        } else if !token.is_empty() {
            if token == expected {
                return true;
            }
            token.clear();
        }
    }
    false
}

fn is_cjk(character: char) -> bool {
    matches!(character as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_tokens() -> EnglishTokenLexicon {
        EnglishTokenLexicon::parse(
            "ai\tAI\tstrong\t100\tpolicy\napi\tAPI\tstrong\t98\tpolicy\nid\tID\tstrong\t86\tpolicy\nmodel\tmodel\tcore\t30\tcore\n",
        )
        .unwrap()
    }

    fn test_associations() -> EnglishTokenAssociations {
        EnglishTokenAssociations::parse("api\t应用程序接口\t1\nai\t人工智能\t1\n").unwrap()
    }

    #[test]
    fn loads_from_files_and_rejects_missing_or_corrupt_files() {
        let directory = std::env::temp_dir().join(format!(
            "cnime-mixed-english-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        assert!(load_tokens_from_path(&directory.join("missing.tsv")).is_err());
        assert!(load_associations_from_path(&directory.join("missing-assoc.tsv")).is_err());

        let tokens_path = directory.join("cnime-english-tokens.tsv");
        let assoc_path = directory.join("cnime-english-token-associations.tsv");
        std::fs::write(&tokens_path, "api\tAPI\tstrong\t98\tpolicy\n").unwrap();
        std::fs::write(&assoc_path, "api\t应用程序接口\t1\n").unwrap();
        assert!(load_tokens_from_path(&tokens_path).is_ok());
        assert!(load_associations_from_path(&assoc_path).is_ok());

        std::fs::write(&tokens_path, "bad-row\n").unwrap();
        std::fs::write(&assoc_path, "# empty\n").unwrap();
        assert!(load_tokens_from_path(&tokens_path).is_err());
        assert!(load_associations_from_path(&assoc_path).is_err());
        std::fs::remove_dir_all(&directory).unwrap();
    }

    fn test_lexicon() -> Lexicon {
        let entries = [
            ("进入", "jin ru", 10_000.0),
            ("浸入", "jin ru", 1_000.0),
            ("时代", "shi dai", 10_000.0),
            ("世代", "shi dai", 1_000.0),
            ("我", "wo", 10_000.0),
            ("爱", "ai", 10_000.0),
            ("生活", "sheng huo", 10_000.0),
            ("使用", "shi yong", 10_000.0),
            ("训练", "xun lian", 10_000.0),
            ("接口", "jie kou", 5_000.0),
            ("借口", "jie kou", 10_000.0),
            ("比赛", "bi sai", 10_000.0),
            ("大屏上", "da ping shang", 10_000.0),
            ("比萨", "bi sa", 8_000.0),
            ("阿平", "a ping", 7_000.0),
            ("上", "shang", 6_000.0),
        ]
        .into_iter()
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.to_owned(),
            pinyin: pinyin.to_owned(),
            weight,
        })
        .collect::<Vec<_>>();
        Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap()
    }

    fn chinese_choice(text: &str, raw: &str) -> ProductDecodeCandidate {
        ProductDecodeCandidate {
            candidate: Candidate {
                stable_id: stable_candidate_id(text, raw),
                term: text.to_owned(),
                pinyin: raw.to_owned(),
                weight: 10.0,
                score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: 5,
                    total_syllables: 5,
                },
                terms: vec![text.to_owned()],
                term_pinyin: vec![raw.to_owned()],
            },
            consumed_input_bytes: raw.len(),
        }
    }

    #[test]
    fn speculative_technical_token_cannot_split_typed_pinyin_and_displace_top_three() {
        let tokens = EnglishTokenLexicon::parse("ide\tIDE\ttechnical\t78\ttest\n").unwrap();
        // 新买的 makes the whole input readable as pinyin, as the product lexicon does.
        let entries = [
            ("新吗", "xin ma"),
            ("帽子", "mao zi"),
            ("新买的", "xin mai de"),
        ]
        .into_iter()
        .map(|(term, pinyin)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight: 10000.0,
        })
        .collect::<Vec<_>>();
        let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let raw = "xinmaidemaozi";
        let mut choices = ["新买的帽子", "新买的耗子", "新卖的帽子"]
            .map(|text| {
                let mut choice = chinese_choice(text, raw);
                choice.candidate.pinyin = "xin mai de mao zi".into();
                choice
            })
            .to_vec();
        let before = choices
            .iter()
            .map(|c| c.candidate.term.clone())
            .collect::<Vec<_>>();
        let result = merge_mixed_english_candidates(
            &tokens,
            &test_associations(),
            &lexicon,
            raw,
            "",
            8,
            &mut choices,
        )
        .unwrap();
        assert_eq!(result.generated, 1);
        assert_eq!(result.inserted, 0);
        assert_eq!(
            choices
                .iter()
                .map(|c| c.candidate.term.clone())
                .collect::<Vec<_>>(),
            before
        );
    }

    fn readable_lexicon(entries: &[(&str, &str)]) -> Lexicon {
        let entries = entries
            .iter()
            .map(|(term, pinyin)| ime_lexicon::SourceEntry {
                term: (*term).into(),
                pinyin: (*pinyin).into(),
                weight: 10000.0,
            })
            .collect::<Vec<_>>();
        Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap()
    }

    #[test]
    fn reported_pingguoshouji_policy_token_cutting_syllables_is_not_offered() {
        let tokens = EnglishTokenLexicon::parse("os\tOS\tstrong\t88\tpolicy\n").unwrap();
        let lexicon = readable_lexicon(&[
            ("苹果手机", "ping guo shou ji"),
            ("评估", "ping gu"),
            ("后记", "hou ji"),
        ]);
        let raw = "pingguoshouji";
        let mut choices = vec![chinese_choice("苹果手机", raw)];
        choices[0].candidate.pinyin = "ping guo shou ji".into();
        let result = merge_mixed_english_candidates(
            &tokens,
            &test_associations(),
            &lexicon,
            raw,
            "",
            8,
            &mut choices,
        )
        .unwrap();
        assert_eq!(result.generated, 1, "评估OS后记 is still recognized");
        assert_eq!(result.inserted, 0);
        assert_eq!(choices[0].candidate.term, "苹果手机");

        // The token in the editor context is evidence; then it may lead.
        let mut with_context = vec![chinese_choice("苹果手机", raw)];
        let merged = merge_mixed_english_candidates(
            &tokens,
            &test_associations(),
            &lexicon,
            raw,
            "升级到最新的OS",
            8,
            &mut with_context,
        )
        .unwrap();
        assert_eq!(merged.inserted, 1);
        assert_eq!(with_context[0].candidate.term, "评估OS后记");
    }

    #[test]
    fn aligned_technical_word_in_readable_pinyin_needs_context() {
        let tokens = EnglishTokenLexicon::parse("gui\tGUI\ttechnical\t80\ttest\n").unwrap();
        let lexicon =
            readable_lexicon(&[("使用", "shi yong"), ("界面", "jie mian"), ("柜", "gui")]);
        let raw = "shiyongguijiemian";
        let mut choices = vec![chinese_choice("使用柜界面", raw)];
        let result = merge_mixed_english_candidates(
            &tokens,
            &test_associations(),
            &lexicon,
            raw,
            "",
            8,
            &mut choices,
        )
        .unwrap();
        assert_eq!(result.inserted, 0, "gui is also a syllable here");
        let mut with_context = vec![chinese_choice("使用柜界面", raw)];
        let merged = merge_mixed_english_candidates(
            &tokens,
            &test_associations(),
            &lexicon,
            raw,
            "这个GUI",
            8,
            &mut with_context,
        )
        .unwrap();
        assert_eq!(merged.inserted, 1);
        assert_eq!(with_context[0].candidate.term, "使用GUI界面");
    }

    #[test]
    fn request_cache_keeps_raw_context_and_association_identities_separate() {
        let lexicon = test_lexicon();
        let tokens = test_tokens();
        let associations = test_associations();
        let mut request = MixedEnglishRequest::new(&lexicon);
        let plain = request.island("jiekou", None).unwrap().unwrap();
        let associated = request
            .island("jiekou", Some((&associations, "api")))
            .unwrap()
            .unwrap();
        assert_eq!(plain.term, "借口");
        assert_eq!(associated.term, "接口");
        assert_eq!(request.island("jiekou", None).unwrap().unwrap(), plain);
        for (raw, context) in [
            ("xunlianmodeljiekou", ""),
            ("xunlianmodeljiekou", "model"),
            ("jinruaishidai", "AI"),
            ("xunlianmodeljiekou", ""),
        ] {
            let mut expected = vec![chinese_choice("训练接口", raw)];
            let mut actual = expected.clone();
            let first = merge_mixed_english_candidates(
                &tokens,
                &associations,
                &lexicon,
                raw,
                context,
                64,
                &mut expected,
            )
            .unwrap();
            let cached = merge_mixed_english_cached(
                &tokens,
                &associations,
                &mut request,
                raw,
                context,
                64,
                &mut actual,
            )
            .unwrap();
            assert_eq!(cached, first);
            assert_eq!(actual, expected);
        }
        assert_eq!(request.generated.len(), 3);
        assert!(request.islands.len() <= 32 && request.exact.len() <= 32);
    }

    #[test]
    fn technical_token_retains_priority_with_context_or_without_an_exact_chinese_path() {
        let tokens = EnglishTokenLexicon::parse("ide\tIDE\ttechnical\t78\ttest\n").unwrap();
        let entries = [
            ("新吗", "xin ma"),
            ("帽子", "mao zi"),
            ("使用", "shi yong"),
            ("开发", "kai fa"),
        ]
        .into_iter()
        .map(|(term, pinyin)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight: 10000.0,
        })
        .collect::<Vec<_>>();
        let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let mut typed = chinese_choice("新买的帽子", "xinmaidemaozi");
        typed.candidate.pinyin = "xin mai de mao zi".into();
        let mut with_context = vec![typed];
        merge_mixed_english_candidates(
            &tokens,
            &test_associations(),
            &lexicon,
            "xinmaidemaozi",
            "选择 IDE",
            8,
            &mut with_context,
        )
        .unwrap();
        assert_eq!(with_context[0].candidate.term, "新吗IDE帽子");
        let mut corrected = chinese_choice("使用一得开发", "shiyongidekaifa");
        corrected.candidate.pinyin = "shi yong yi de kai fa".into();
        let mut without_chinese = vec![corrected];
        merge_mixed_english_candidates(
            &tokens,
            &test_associations(),
            &lexicon,
            "shiyongidekaifa",
            "",
            8,
            &mut without_chinese,
        )
        .unwrap();
        assert_eq!(without_chinese[1].candidate.term, "使用IDE开发");
    }

    #[test]
    fn parsed_data_preserves_ai_and_industry_casing() {
        let tokens = EnglishTokenLexicon::parse(
            "ai\tAI\tstrong\t100\tpolicy\napi\tAPI\tstrong\t98\tpolicy\nchatgpt\tChatGPT\tstrong\t95\tpolicy\nopenai\tOpenAI\tstrong\t94\tpolicy\n",
        )
        .expect("English tokens parse");
        let associations =
            EnglishTokenAssociations::parse("api\t应用程序接口\t1\nai\t人工智能\t1\n")
                .expect("English associations parse");
        assert_eq!(tokens.tokens("ai")[0].surface, "AI");
        assert_eq!(tokens.tokens("api")[0].surface, "API");
        assert_eq!(tokens.tokens("chatgpt")[0].surface, "ChatGPT");
        assert_eq!(tokens.tokens("openai")[0].surface, "OpenAI");
        assert!(associations.candidate_score("api", "接口") > 0);
        assert_eq!(associations.candidate_score("api", "借口"), 0);
    }

    #[test]
    fn lowercase_ai_is_recalled_and_promoted_between_two_coherent_chinese_islands() {
        let raw = "jinruaishidai";
        let mut candidates = vec![chinese_choice("进入爱时代", raw)];
        let merged = merge_mixed_english_candidates(
            &test_tokens(),
            &test_associations(),
            &test_lexicon(),
            raw,
            "",
            8,
            &mut candidates,
        )
        .unwrap();
        assert_eq!(merged.inserted, 1);
        assert!(merged.promoted_top1);
        assert_eq!(candidates[0].candidate.term, "进入AI时代");
        assert_eq!(candidates[0].consumed_input_bytes, raw.len());
    }

    #[test]
    fn one_syllable_left_island_protects_wo_ai_shenghuo() {
        let raw = "woaishenghuo";
        let mut candidates = vec![chinese_choice("我爱生活", raw)];
        let merged = merge_mixed_english_candidates(
            &test_tokens(),
            &test_associations(),
            &test_lexicon(),
            raw,
            "",
            8,
            &mut candidates,
        )
        .unwrap();
        assert_eq!(merged.inserted, 0);
        assert_eq!(candidates[0].candidate.term, "我爱生活");
    }

    #[test]
    fn repeated_document_token_promotes_general_english_recall() {
        let raw = "shiyongmodelxunlian";
        let lexicon = test_lexicon();
        let tokens = test_tokens();

        let mut without_context = vec![chinese_choice("使用某得训练", raw)];
        merge_mixed_english_candidates(
            &tokens,
            &test_associations(),
            &lexicon,
            raw,
            "",
            8,
            &mut without_context,
        )
        .unwrap();
        assert_eq!(without_context[0].candidate.term, "使用某得训练");
        assert!(
            without_context
                .iter()
                .any(|choice| choice.candidate.term == "使用model训练")
        );

        let mut with_context = vec![chinese_choice("使用某得训练", raw)];
        let merged = merge_mixed_english_candidates(
            &tokens,
            &test_associations(),
            &lexicon,
            raw,
            "previous model output",
            8,
            &mut with_context,
        )
        .unwrap();
        assert!(merged.promoted_top1);
        assert_eq!(with_context[0].candidate.term, "使用model训练");
    }

    #[test]
    fn dictionary_association_selects_api_interface_over_general_homophone() {
        let raw = "shiyongapijiekou";
        let mut candidates = vec![chinese_choice("使用阿皮借口", raw)];
        merge_mixed_english_candidates(
            &test_tokens(),
            &test_associations(),
            &test_lexicon(),
            raw,
            "",
            8,
            &mut candidates,
        )
        .unwrap();
        assert_eq!(candidates[0].candidate.term, "使用API接口");
    }

    #[test]
    fn token_boundary_cannot_complete_an_incomplete_chinese_island() {
        let raw = "bisaidapingshang";
        let mut candidates = vec![chinese_choice("比赛大屏上", raw)];
        let merged = merge_mixed_english_candidates(
            &test_tokens(),
            &test_associations(),
            &test_lexicon(),
            raw,
            "",
            8,
            &mut candidates,
        )
        .unwrap();
        assert_eq!(merged.inserted, 0);
        assert_eq!(candidates[0].candidate.term, "比赛大屏上");
    }

    #[test]
    fn short_token_requires_two_direct_whole_chinese_islands() {
        let raw = "bisaidapingshang";
        let mut candidates = vec![chinese_choice("比赛大屏上", raw)];
        let merged = merge_mixed_english_candidates(
            &test_tokens(),
            &test_associations(),
            &test_lexicon(),
            raw,
            "",
            8,
            &mut candidates,
        )
        .unwrap();
        assert_eq!(merged.inserted, 0);
        assert_eq!(candidates[0].candidate.term, "比赛大屏上");
    }
}
