use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::io;
use std::path::Path;
use std::sync::OnceLock;

use super::*;

const MAX_SINGLE_TOKEN_SPANS: usize = 8;
const MAX_PAIR_TOKEN_SPANS: usize = 6;
const MIN_READABLE_PINYIN_ISLAND_SYLLABLES: usize = 2;
const MIXED_ISLAND_TOP_K: usize = 8;
const MIXED_ISLAND_BEAM_WIDTH: usize = 16;
/// Full-pinyin readings of the whole input consulted for syllable boundaries.
const MAX_RAW_READINGS: usize = 16;

/// Standard toneless Mandarin syllables used to avoid treating an unfinished trailing pinyin
/// syllable (such as `womenzh` or `womenai`) as a speculative English suffix.
const MANDARIN_SYLLABLES: &[&str] = &[
    "a", "ai", "an", "ang", "ao", "ba", "bai", "ban", "bang", "bao", "bei", "ben", "beng", "bi",
    "bian", "biang", "biao", "bie", "bin", "bing", "bo", "bu", "ca", "cai", "can", "cang", "cao",
    "ce", "cei", "cen", "ceng", "cha", "chai", "chan", "chang", "chao", "che", "chen", "cheng",
    "chi", "chong", "chou", "chu", "chua", "chuai", "chuan", "chuang", "chui", "chun", "chuo",
    "ci", "cong", "cou", "cu", "cuan", "cui", "cun", "cuo", "da", "dai", "dan", "dang", "dao",
    "de", "dei", "den", "deng", "di", "dia", "dian", "diao", "die", "ding", "diu", "dong", "dou",
    "du", "duan", "dui", "dun", "duo", "e", "ei", "en", "eng", "er", "fa", "fan", "fang", "fei",
    "fen", "feng", "fiao", "fo", "fou", "fu", "ga", "gai", "gan", "gang", "gao", "ge", "gei",
    "gen", "geng", "gong", "gou", "gu", "gua", "guai", "guan", "guang", "gui", "gun", "guo",
    "ha", "hai", "han", "hang", "hao", "he", "hei", "hen", "heng", "hong", "hou", "hu", "hua",
    "huai", "huan", "huang", "hui", "hun", "huo", "ji", "jia", "jian", "jiang", "jiao", "jie",
    "jin", "jing", "jiong", "jiu", "ju", "juan", "jue", "jun", "ka", "kai", "kan", "kang", "kao",
    "ke", "kei", "ken", "keng", "kong", "kou", "ku", "kua", "kuai", "kuan", "kuang", "kui",
    "kun", "kuo", "la", "lai", "lan", "lang", "lao", "le", "lei", "leng", "li", "lia", "lian",
    "liang", "liao", "lie", "lin", "ling", "liu", "lo", "long", "lou", "lu", "luan", "lun", "luo",
    "lv", "lve", "ma", "mai", "man", "mang", "mao", "me", "mei", "men", "meng", "mi", "mian",
    "miao", "mie", "min", "ming", "miu", "mo", "mou", "mu", "na", "nai", "nan", "nang", "nao",
    "ne", "nei", "nen", "neng", "ni", "nian", "niang", "niao", "nie", "nin", "ning", "niu",
    "nong", "nou", "nu", "nuan", "nuo", "nv", "nve", "o", "ou", "pa", "pai", "pan", "pang", "pao",
    "pei", "pen", "peng", "pi", "pian", "piao", "pie", "pin", "ping", "po", "pou", "pu", "qi",
    "qia", "qian", "qiang", "qiao", "qie", "qin", "qing", "qiong", "qiu", "qu", "quan", "que",
    "qun", "ran", "rang", "rao", "re", "ren", "reng", "ri", "rong", "rou", "ru", "rua", "ruan",
    "rui", "run", "ruo", "sa", "sai", "san", "sang", "sao", "se", "sen", "seng", "sha", "shai",
    "shan", "shang", "shao", "she", "shei", "shen", "sheng", "shi", "shou", "shu", "shua",
    "shuai", "shuan", "shuang", "shui", "shun", "shuo", "si", "song", "sou", "su", "suan",
    "sui", "sun", "suo", "ta", "tai", "tan", "tang", "tao", "te", "tei", "teng", "ti", "tian",
    "tiao", "tie", "ting", "tong", "tou", "tu", "tuan", "tui", "tun", "tuo", "wa", "wai", "wan",
    "wang", "wei", "wen", "weng", "wo", "wu", "xi", "xia", "xian", "xiang", "xiao", "xie", "xin",
    "xing", "xiong", "xiu", "xu", "xuan", "xue", "xun", "ya", "yan", "yang", "yao", "ye", "yi",
    "yin", "ying", "yo", "yong", "you", "yu", "yuan", "yue", "yun", "za", "zai", "zan", "zang",
    "zao", "ze", "zei", "zen", "zeng", "zha", "zhai", "zhan", "zhang", "zhao", "zhe", "zhei",
    "zhen", "zheng", "zhi", "zhong", "zhou", "zhu", "zhua", "zhuai", "zhuan", "zhuang", "zhui",
    "zhun", "zhuo", "zi", "zong", "zou", "zu", "zuan", "zui", "zun", "zuo",
];

fn is_mandarin_syllable_prefix(slice: &str) -> bool {
    let idx = MANDARIN_SYLLABLES.partition_point(|syl| *syl < slice);
    MANDARIN_SYLLABLES
        .get(idx)
        .is_some_and(|syl| syl.starts_with(slice))
}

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

#[derive(Clone, Debug)]
struct TrieNode {
    children: [u32; 26],
    token_offset: u32,
    token_count: u16,
    has_cased_descendant: bool,
}

impl TrieNode {
    const fn empty() -> Self {
        Self {
            children: [0; 26],
            token_offset: 0,
            token_count: 0,
            has_cased_descendant: false,
        }
    }
}

#[derive(Debug)]
struct EnglishTokenLexicon {
    nodes: Vec<TrieNode>,
    flat_tokens: Vec<EnglishToken>,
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
        let mut nodes = vec![TrieNode::empty()];
        let mut flat_tokens = Vec::with_capacity(by_key.len());
        for (key, mut values) in by_key {
            values.sort_by(|left, right| {
                right
                    .priority
                    .cmp(&left.priority)
                    .then_with(|| right.tier.cmp(&left.tier))
                    .then_with(|| left.surface.cmp(&right.surface))
            });
            let cased = values.iter().any(|token| {
                (token.tier == EnglishTokenTier::Strong
                    || (token.tier == EnglishTokenTier::Technical && token.priority >= 64))
                    && token.surface.bytes().any(|b| b.is_ascii_uppercase())
            });
            let mut cur = 0_usize;
            if cased {
                nodes[cur].has_cased_descendant = true;
            }
            for byte in key.bytes() {
                let slot = usize::from(byte - b'a');
                let mut next = nodes[cur].children[slot] as usize;
                if next == 0 {
                    next = nodes.len();
                    nodes.push(TrieNode::empty());
                    nodes[cur].children[slot] = next as u32;
                }
                cur = next;
                if cased {
                    nodes[cur].has_cased_descendant = true;
                }
            }
            let offset = flat_tokens.len() as u32;
            let count = values.len() as u16;
            flat_tokens.extend(values);
            nodes[cur].token_offset = offset;
            nodes[cur].token_count = count;
        }
        Ok(Self {
            nodes,
            flat_tokens,
            maximum_key_bytes,
        })
    }

    fn node_tokens(&self, node_idx: usize) -> &[EnglishToken] {
        let node = &self.nodes[node_idx];
        if node.token_count == 0 {
            &[]
        } else {
            let start = node.token_offset as usize;
            let end = start + usize::from(node.token_count);
            &self.flat_tokens[start..end]
        }
    }

    fn walk_node(&self, key: &str) -> Option<usize> {
        let mut cur = 0_usize;
        for byte in key.bytes() {
            if !byte.is_ascii_lowercase() {
                return None;
            }
            let next = self.nodes[cur].children[usize::from(byte - b'a')] as usize;
            if next == 0 {
                return None;
            }
            cur = next;
        }
        Some(cur)
    }

    fn tokens(&self, key: &str) -> &[EnglishToken] {
        self.walk_node(key)
            .map_or(&[], |node| self.node_tokens(node))
    }

    /// Walks all matching tokens starting at `start` in `raw` up to `max_end` in one pass.
    fn scan_from(
        &self,
        raw: &str,
        start: usize,
        max_end: usize,
        mut visit: impl FnMut(usize, &[EnglishToken]),
    ) {
        let bytes = raw.as_bytes();
        let limit = max_end
            .min(bytes.len())
            .min(start.saturating_add(self.maximum_key_bytes));
        let mut cur = 0_usize;
        for (pos, &byte) in bytes.iter().enumerate().take(limit).skip(start) {
            if !byte.is_ascii_lowercase() {
                break;
            }
            let next = self.nodes[cur].children[usize::from(byte - b'a')] as usize;
            if next == 0 {
                break;
            }
            cur = next;
            let end = pos + 1;
            if end >= start + 2 {
                let slice = self.node_tokens(cur);
                if !slice.is_empty() {
                    visit(end, slice);
                }
            }
        }
    }

    /// Checks whether `typed_cased` (such as `"Open"` from `converted_prefix = "…O"` + `raw = "pen"`)
    /// is an exact case-matching prefix of a Strong or high-priority Technical token (such as `"OpenAI"`).
    fn has_exact_case_token_prefix(&self, typed_cased: &str) -> bool {
        let lower = typed_cased.to_ascii_lowercase();
        let Some(start_node) = self.walk_node(&lower) else {
            return false;
        };
        if !self.nodes[start_node].has_cased_descendant {
            return false;
        }
        let mut stack = vec![start_node];
        let mut visited = 0_usize;
        while let Some(node_idx) = stack.pop() {
            visited += 1;
            if visited > 128 {
                break;
            }
            for token in self.node_tokens(node_idx) {
                if (token.tier == EnglishTokenTier::Strong
                    || (token.tier == EnglishTokenTier::Technical && token.priority >= 64))
                    && token.surface.starts_with(typed_cased)
                {
                    return true;
                }
            }
            for &child in &self.nodes[node_idx].children {
                if child != 0 && self.nodes[child as usize].has_cased_descendant {
                    stack.push(child as usize);
                }
            }
        }
        false
    }
}

#[derive(Clone, Debug)]
struct TokenMatch {
    start: usize,
    end: usize,
    token: EnglishToken,
    context_repeated: bool,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct MixedEnglishMerge {
    pub generated: usize,
    pub inserted: usize,
    pub promoted_top1: bool,
    pub blocks_mixed_abbreviation: bool,
}

#[derive(Clone, Debug)]
struct GeneratedMixedCandidate {
    choice: ProductDecodeCandidate,
    prefix_choice: Option<ProductDecodeCandidate>,
    token: EnglishToken,
    second_token: Option<EnglishToken>,
    context_repeated: bool,
    cased_continuation: bool,
    adjacency_corroborated: bool,
    token_start: usize,
    token_end: usize,
}

impl GeneratedMixedCandidate {
    fn blocks_abbreviation(&self) -> bool {
        self.cased_continuation
            || self.context_repeated
            || self.adjacency_corroborated
            || self.second_token.is_some()
            || (self.token.tier == EnglishTokenTier::Strong && self.token.key.len() >= 3)
            || (self.token.tier == EnglishTokenTier::Technical
                && self.token.priority >= 64
                && self.token.key.len() >= 4)
    }

    fn beats_single_edit_chinese_typo(&self, raw_len: usize) -> bool {
        self.cased_continuation
            || self.context_repeated
            || (self.token_start == 0
                && self.token_end == raw_len
                && (self.token.tier == EnglishTokenTier::Strong
                    || (self.token.tier == EnglishTokenTier::Technical
                        && self.token.priority >= 64
                        && self.token.key.len() >= 4)))
            || (self.token.tier == EnglishTokenTier::Strong && self.token.key.len() >= 4)
    }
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

pub fn initialize_from_paths(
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

#[cfg(any(test, feature = "test-fixtures"))]
pub fn initialize_test_fixture() {
    let _ = PRODUCT_TOKENS.get_or_init(|| {
        EnglishTokenLexicon::parse(
            "ai\tAI\tstrong\t100\tpolicy\napi\tAPI\tstrong\t98\tpolicy\ngithub\tGitHub\tstrong\t92\tpolicy\ndocker\tDocker\tstrong\t88\tpolicy\nrust\tRust\tstrong\t88\tpolicy\nopenai\tOpenAI\tstrong\t96\tpolicy\nppt\tPPT\ttechnical\t78\textended\ngui\tGUI\ttechnical\t78\textended\nmodel\tmodel\tcore\t30\tcore\n",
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
pub fn is_english_word(raw: &str) -> bool {
    product_tokens()
        .tokens(raw)
        .iter()
        .any(|token| raw.len() >= token.tier.minimum_key_bytes())
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct IslandCacheKey {
    raw: String,
    min_syllables: usize,
    require_coverage: bool,
    left_context: String,
    left_token: Option<String>,
    right_token: Option<String>,
}

/// Optional character-language continuation scorer `(history, text) -> Option<log_prob>`.
pub type MixedLanguageScorer<'a> = &'a (dyn Fn(&str, &str) -> Option<f32> + Sync);

/// Scoped to one Decode and its borrowed lexicon. Results cannot outlive a key,
/// context or engine change. Associations and neighbor tokens remain part of each island key.
pub struct MixedEnglishRequest<'a> {
    lexicon: &'a Lexicon,
    default_context: String,
    converted_prefix: String,
    lm_scorer: Option<MixedLanguageScorer<'a>>,
    exact: BTreeMap<String, bool>,
    islands: BTreeMap<IslandCacheKey, Option<(Candidate, f32)>>,
    generated: Vec<(String, String, String, Vec<GeneratedMixedCandidate>)>,
    readings: Option<(String, Option<Vec<BTreeSet<usize>>>)>,
}

impl<'a> MixedEnglishRequest<'a> {
    pub fn new(lexicon: &'a Lexicon) -> Self {
        Self {
            lexicon,
            default_context: String::new(),
            converted_prefix: String::new(),
            lm_scorer: None,
            exact: BTreeMap::new(),
            islands: BTreeMap::new(),
            generated: Vec::new(),
            readings: None,
        }
    }

    pub fn with_context(
        lexicon: &'a Lexicon,
        immediate_context: &str,
        converted_prefix: &str,
        lm_scorer: Option<MixedLanguageScorer<'a>>,
    ) -> Self {
        Self {
            lexicon,
            default_context: immediate_context.to_owned(),
            converted_prefix: converted_prefix.to_owned(),
            lm_scorer,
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
        if raw.is_empty() {
            return Ok(false);
        }
        if let Some(value) = self.exact.get(raw) {
            return Ok(*value);
        }
        let value = is_exact_pinyin_island(self.lexicon, raw)?;
        if self.exact.len() < 48 {
            self.exact.insert(raw.to_owned(), value);
        }
        Ok(value)
    }

    #[allow(clippy::too_many_arguments)]
    fn island_with_policy(
        &mut self,
        raw: &str,
        min_syllables: usize,
        require_coverage: bool,
        left_context: &str,
        left_token: Option<&str>,
        right_token: Option<&str>,
        associations: &EnglishTokenAssociations,
    ) -> io::Result<Option<(Candidate, f32)>> {
        let key = IslandCacheKey {
            raw: raw.to_owned(),
            min_syllables,
            require_coverage,
            left_context: left_context.to_owned(),
            left_token: left_token.map(str::to_owned),
            right_token: right_token.map(str::to_owned),
        };
        if let Some(value) = self.islands.get(&key) {
            return Ok(value.clone());
        }
        let value = resolve_chinese_island(
            self.lexicon,
            raw,
            min_syllables,
            require_coverage,
            left_context,
            left_token,
            right_token,
            Some(associations),
            self.lm_scorer,
        )?;
        if self.islands.len() < 48 {
            self.islands.insert(key, value.clone());
        }
        Ok(value)
    }

    #[cfg(test)]
    fn island(
        &mut self,
        raw: &str,
        association: Option<(&EnglishTokenAssociations, &str)>,
    ) -> io::Result<Option<Candidate>> {
        let key = IslandCacheKey {
            raw: raw.to_owned(),
            min_syllables: MIN_READABLE_PINYIN_ISLAND_SYLLABLES,
            require_coverage: true,
            left_context: String::new(),
            left_token: association.map(|(_, token)| token.to_owned()),
            right_token: None,
        };
        if let Some(value) = self.islands.get(&key) {
            return Ok(value.as_ref().map(|(c, _)| c.clone()));
        }
        let value = resolve_chinese_island(
            self.lexicon,
            raw,
            MIN_READABLE_PINYIN_ISLAND_SYLLABLES,
            true,
            "",
            association.map(|(_, token)| token),
            None,
            association.map(|(assoc, _)| assoc),
            self.lm_scorer,
        )?;
        if self.islands.len() < 48 {
            self.islands.insert(key, value.clone());
        }
        Ok(value.map(|(c, _)| c))
    }

    pub fn merge(
        &mut self,
        raw: &str,
        context: &str,
        limit: usize,
        candidates: &mut Vec<ProductDecodeCandidate>,
    ) -> io::Result<MixedEnglishMerge> {
        let effective_context = if context.is_empty() && !self.default_context.is_empty() {
            self.default_context.clone()
        } else {
            context.to_owned()
        };
        self.merge_internal(raw, &effective_context, None, limit, candidates)
    }

    pub fn merge_for_resolution(
        &mut self,
        raw: &str,
        resolution: &CandidateResolution,
        limit: usize,
        candidates: &mut Vec<ProductDecodeCandidate>,
    ) -> io::Result<MixedEnglishMerge> {
        let context = self.default_context.clone();
        self.merge_internal(raw, &context, Some(resolution), limit, candidates)
    }

    /// Synthesizes a direct `CandidateResolution` when pure Chinese decoding and abbreviation
    /// decoding both returned `None` (for example `github` -> `GitHub`, `githubshangdedongxi` ->
    /// `GitHub上的东西`, or `baGitHubshang…` -> `ub上的东西`).
    pub fn synthesize_fallback_resolution(
        &mut self,
        raw: &str,
        limit: usize,
    ) -> io::Result<Option<CandidateResolution>> {
        if limit == 0 || raw.len() < 2 || !raw.bytes().all(|b| b.is_ascii_lowercase()) {
            return Ok(None);
        }
        let mut probe = Vec::new();
        let context = self.default_context.clone();
        let merge = self.merge_internal(raw, &context, None, limit, &mut probe)?;
        if merge.inserted == 0 || probe.is_empty() {
            return Ok(None);
        }
        let consumed_input_bytes = probe
            .iter()
            .map(|choice| choice.consumed_input_bytes)
            .max()
            .unwrap_or(0);
        if consumed_input_bytes == 0 {
            return Ok(None);
        }
        let candidates = probe
            .into_iter()
            .filter(|choice| choice.consumed_input_bytes == consumed_input_bytes)
            .map(|choice| choice.candidate)
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return Ok(None);
        }
        Ok(Some(CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes,
            correction_cost: 0,
            correction_count: 0,
            correction: None,
            candidates,
        }))
    }

    fn merge_internal(
        &mut self,
        raw: &str,
        context: &str,
        resolution: Option<&CandidateResolution>,
        limit: usize,
        candidates: &mut Vec<ProductDecodeCandidate>,
    ) -> io::Result<MixedEnglishMerge> {
        if raw.len() < 2 || !raw.bytes().all(|byte| byte.is_ascii_lowercase()) {
            return Ok(MixedEnglishMerge::default());
        }
        let tokens = PRODUCT_TOKENS.get().ok_or_else(|| {
            io::Error::other("English token lexicon was not loaded from engine-current.json")
        })?;
        let associations = PRODUCT_ASSOCIATIONS.get().ok_or_else(|| {
            io::Error::other("English token associations were not loaded from engine-current.json")
        })?;
        merge_mixed_english_cached(
            tokens,
            associations,
            self,
            raw,
            context,
            resolution,
            limit,
            candidates,
        )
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
        None,
        product_limit,
        candidates,
    )
}

#[allow(clippy::too_many_arguments)]
fn merge_mixed_english_cached(
    tokens: &EnglishTokenLexicon,
    associations: &EnglishTokenAssociations,
    request: &mut MixedEnglishRequest<'_>,
    raw_input: &str,
    immediate_context: &str,
    resolution: Option<&CandidateResolution>,
    product_limit: usize,
    candidates: &mut Vec<ProductDecodeCandidate>,
) -> io::Result<MixedEnglishMerge> {
    if product_limit == 0
        || raw_input.len() < 2
        || !raw_input.bytes().all(|byte| byte.is_ascii_lowercase())
    {
        return Ok(MixedEnglishMerge::default());
    }
    let original_top1 = candidates.first().map(|choice| choice.candidate.stable_id);
    let prefix_snapshot = request.converted_prefix.clone();
    let mut generated = if let Some((_, _, _, value)) =
        request
            .generated
            .iter()
            .find(|(raw, context, conv, _)| {
                raw == raw_input && context == immediate_context && *conv == prefix_snapshot
            }) {
        value.clone()
    } else {
        let value = generate_mixed_english_candidates(
            tokens,
            associations,
            request,
            raw_input,
            immediate_context,
        )?;
        if request.generated.len() < 6 {
            request.generated.push((
                raw_input.to_owned(),
                immediate_context.to_owned(),
                prefix_snapshot,
                value.clone(),
            ));
        }
        value
    };
    if generated.is_empty() {
        return Ok(MixedEnglishMerge::default());
    }
    let generated_count = generated.len();
    generated.sort_by(|left, right| {
        let left_two_strong = left.token.tier == EnglishTokenTier::Strong
            && left
                .second_token
                .as_ref()
                .is_some_and(|t| t.tier == EnglishTokenTier::Strong);
        let right_two_strong = right.token.tier == EnglishTokenTier::Strong
            && right
                .second_token
                .as_ref()
                .is_some_and(|t| t.tier == EnglishTokenTier::Strong);
        right
            .cased_continuation
            .cmp(&left.cased_continuation)
            .then_with(|| right.context_repeated.cmp(&left.context_repeated))
            .then_with(|| right_two_strong.cmp(&left_two_strong))
            .then_with(|| right.token.tier.cmp(&left.token.tier))
            .then_with(|| right.adjacency_corroborated.cmp(&left.adjacency_corroborated))
            .then_with(|| right.token.priority.cmp(&left.token.priority))
            .then_with(|| {
                right
                    .choice
                    .candidate
                    .weight
                    .total_cmp(&left.choice.candidate.weight)
            })
            .then_with(|| left.choice.candidate.term.cmp(&right.choice.candidate.term))
    });

    let readings = request.readings(raw_input)?;
    let readable_as_exact_pinyin = readings.is_some();
    let active_zero_edit_completion = resolution.is_some_and(|res| {
        res.kind == CandidateResolutionKind::Completion
            && res.correction_count == 0
            && res.consumed_input_bytes == raw_input.len()
    });
    let single_edit_full_chinese = resolution.is_some_and(|res| {
        res.correction_count == 1
            && res.consumed_input_bytes == raw_input.len()
            && res.kind != CandidateResolutionKind::Completion
    });
    let existing_has_full_consumption = candidates
        .first()
        .is_some_and(|choice| choice.consumed_input_bytes == raw_input.len());

    let mut inserted = 0;
    let mut blocks_mixed_abbreviation = false;
    let mut insertion_offsets = BTreeMap::<usize, usize>::new();
    let mut deferred_prefixes = Vec::<ProductDecodeCandidate>::new();

    for item in generated {
        // An unfinished 0-edit Chinese word completion (`chaos` -> 超市, `wangs` -> 网上) must
        // not flicker to an uncorroborated lowercase English reading mid-keystroke.
        if active_zero_edit_completion && !item.cased_continuation && !item.context_repeated {
            continue;
        }
        if candidates.iter().any(|current| {
            (current.candidate.stable_id == item.choice.candidate.stable_id
                || current.candidate.term == item.choice.candidate.term)
                && current.consumed_input_bytes == item.choice.consumed_input_bytes
        }) {
            if item.blocks_abbreviation() {
                blocks_mixed_abbreviation = true;
            }
            continue;
        }
        // Regime B: when the whole input already reads as 0-edit Chinese pinyin and the editor
        // context does not contain the token, only a Strong policy token aligned with syllable
        // boundaries of such a reading may compete (进入AI时代, 使用API接口; docs/115).
        if readable_as_exact_pinyin
            && !item.cased_continuation
            && !item.context_repeated
            && let Some(readings) = readings.as_ref()
        {
            let aligned = item.second_token.is_none()
                && item.token_start > 0
                && item.token_end < raw_input.len()
                && readings.iter().any(|boundaries| {
                    boundaries.contains(&item.token_start) && boundaries.contains(&item.token_end)
                });
            if item.token.tier != EnglishTokenTier::Strong || !aligned {
                continue;
            }
        }

        if single_edit_full_chinese
            && !item.beats_single_edit_chinese_typo(raw_input.len())
            && item.token.tier != EnglishTokenTier::Strong
        {
            continue;
        }

        let is_standalone_token =
            item.second_token.is_none() && item.token_start == 0 && item.token_end == raw_input.len();
        let existing_whole_count = candidates
            .iter()
            .filter(|c| c.consumed_input_bytes == raw_input.len())
            .count();

        let base_index = if item.cased_continuation || item.context_repeated {
            0
        } else if is_standalone_token && !candidates.is_empty() {
            // Standalone whole-input words (`docker`, `python`, `rust`, `chatgpt`) keep any
            // existing Chinese primary/typo/abbreviation Top-3 rows ahead of them (`docs/155`),
            // while placing the cased English token on page 1 (or #1 when NoCandidates like `github`).
            let is_abbr = resolution
                .is_some_and(|r| crate::product_candidates::is_abbreviation_input(raw_input, r));
            if existing_whole_count >= 2 || is_abbr {
                3.min(candidates.len())
            } else {
                1.min(candidates.len())
            }
        } else if single_edit_full_chinese && !item.beats_single_edit_chinese_typo(raw_input.len())
        {
            2
        } else if !readable_as_exact_pinyin {
            // Regime A: the raw input cannot be segmented as 0-edit pure Chinese pinyin.
            // If no existing row consumes the full input (only partial prefix characters like `把`),
            // or the existing full row needed >=2 typo edits (`docker` -> `多次而`), any Strong or
            // Technical(>=64) complete mixed interpretation leads at index 0.
            let multi_edit_base = resolution.is_some_and(|res| res.correction_count >= 2);
            if (!existing_has_full_consumption || multi_edit_base || item.adjacency_corroborated)
                && (item.token.tier == EnglishTokenTier::Strong
                    || (item.token.tier == EnglishTokenTier::Technical && item.token.priority >= 64))
            {
                0
            } else {
                item.token.tier.default_insert_index()
            }
        } else {
            item.token.tier.default_insert_index()
        };

        if item.blocks_abbreviation() {
            blocks_mixed_abbreviation = true;
        }
        if let Some(prefix) = item.prefix_choice
            && !existing_has_full_consumption
            && deferred_prefixes.is_empty()
        {
            deferred_prefixes.push(prefix);
        }

        let offset = insertion_offsets.entry(base_index).or_default();
        let index = base_index.saturating_add(*offset).min(candidates.len());
        candidates.insert(index, item.choice);
        *offset = offset.saturating_add(1);
        inserted += 1;
    }

    for prefix in deferred_prefixes {
        if candidates.len() >= product_limit {
            break;
        }
        if candidates.iter().any(|current| {
            current.candidate.term == prefix.candidate.term
                && current.consumed_input_bytes == prefix.consumed_input_bytes
        }) {
            continue;
        }
        let complete_prefix_end = candidates
            .iter()
            .position(|c| c.consumed_input_bytes < raw_input.len())
            .unwrap_or(candidates.len());
        candidates.insert(complete_prefix_end, prefix);
    }

    candidates.truncate(product_limit);
    Ok(MixedEnglishMerge {
        generated: generated_count,
        inserted,
        promoted_top1: candidates.first().map(|choice| choice.candidate.stable_id) != original_top1,
        blocks_mixed_abbreviation,
    })
}

fn trailing_ascii_letters(prefix: &str) -> &str {
    let start = prefix
        .char_indices()
        .rev()
        .take_while(|(_, ch)| ch.is_ascii_alphabetic())
        .last()
        .map_or(prefix.len(), |(idx, _)| idx);
    &prefix[start..]
}

fn generate_mixed_english_candidates(
    tokens: &EnglishTokenLexicon,
    associations: &EnglishTokenAssociations,
    request: &mut MixedEnglishRequest<'_>,
    raw_input: &str,
    immediate_context: &str,
) -> io::Result<Vec<GeneratedMixedCandidate>> {
    let mut generated = Vec::<GeneratedMixedCandidate>::new();
    let mut surfaces = BTreeSet::<String>::new();

    // 1. CamelCase / TitleCase continuation across `converted_prefix` + `raw_input`
    // (for example `baGitHubshang…` -> `converted_prefix = "把GitH"`, `raw_input = "ubshang…"`).
    let ascii_tail = trailing_ascii_letters(&request.converted_prefix).to_owned();
    if !ascii_tail.is_empty() && ascii_tail.len() <= 24 {
        let readable_raw = request.readings(raw_input)?.is_some();
        generate_cased_continuations(
            tokens,
            associations,
            request,
            &ascii_tail,
            raw_input,
            readable_raw,
            &mut surfaces,
            &mut generated,
        )?;
    }

    // 2. Scan candidate lowercase English token spans via the Trie.
    let readable_as_exact_pinyin = request.readings(raw_input)?.is_some();
    let full_left_context = format!("{immediate_context}{}", request.converted_prefix);
    let spans = collect_token_matches(
        tokens,
        raw_input,
        &full_left_context,
        readable_as_exact_pinyin,
    );
    if spans.is_empty() {
        return Ok(generated);
    }

    // 3. Evaluate single-token paths: `<EN>`, `<EN>+<ZH>`, `<ZH>+<EN>`, `<ZH>+<EN>+<ZH>`.
    for matched in &spans {
        let left_raw = &raw_input[..matched.start];
        let right_raw = &raw_input[matched.end..];

        // Standalone `<EN>` (`0..n`).
        if left_raw.is_empty() && right_raw.is_empty() {
            if (readable_as_exact_pinyin || matched.token.key.len() < 3) && !matched.context_repeated
            {
                continue;
            }
            if !surfaces.insert(matched.token.surface.clone()) {
                continue;
            }
            let stable_reading = format!(
                "mixed:{}:0-{}:{}",
                raw_input, matched.end, matched.token.key
            );
            let candidate = Candidate {
                stable_id: stable_candidate_id(&matched.token.surface, &stable_reading),
                term: matched.token.surface.clone(),
                pinyin: stable_reading,
                weight: 10.0 + f32::from(matched.token.priority) / 5.0,
                score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::RecallOnly,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: 1,
                    total_syllables: 1,
                },
                terms: vec![matched.token.surface.clone()],
                term_pinyin: vec![format!("<ascii:{}>", matched.token.key)],
            };
            generated.push(GeneratedMixedCandidate {
                choice: ProductDecodeCandidate {
                    candidate,
                    consumed_input_bytes: raw_input.len(),
                },
                prefix_choice: None,
                token: matched.token.clone(),
                second_token: None,
                context_repeated: matched.context_repeated,
                cased_continuation: false,
                adjacency_corroborated: false,
                token_start: 0,
                token_end: raw_input.len(),
            });
            continue;
        }

        // In Regime B (whole input is valid 0-edit Chinese pinyin), protect short 1-syllable
        // words (`我爱生活`, `我们爱`) unless context explicitly repeats a >=3-letter token.
        let min_syllables = if !readable_as_exact_pinyin
            || (matched.context_repeated && matched.token.key.len() >= 3)
        {
            1
        } else {
            MIN_READABLE_PINYIN_ISLAND_SYLLABLES
        };
        let require_coverage = readable_as_exact_pinyin && !matched.context_repeated;

        if (!left_raw.is_empty() && !request.exact(left_raw)?)
            || (!right_raw.is_empty() && !request.exact(right_raw)?)
        {
            continue;
        }

        let left_resolved = if left_raw.is_empty() {
            None
        } else {
            let Some(res) = request.island_with_policy(
                left_raw,
                min_syllables,
                require_coverage,
                &full_left_context,
                None,
                Some(matched.token.key.as_str()),
                associations,
            )?
            else {
                continue;
            };
            Some(res)
        };

        let right_resolved = if right_raw.is_empty() {
            None
        } else {
            let Some(res) = request.island_with_policy(
                right_raw,
                min_syllables,
                require_coverage,
                "",
                Some(matched.token.key.as_str()),
                None,
                associations,
            )?
            else {
                continue;
            };
            Some(res)
        };

        // Preserve docs/115 protection on readable pure-Chinese inputs (`bisaidapingshang` ->
        // 比赛大屏上, not 比萨ID阿屏上).
        if readable_as_exact_pinyin
            && !matched.context_repeated
            && matched.token.tier == EnglishTokenTier::Strong
            && matched.token.key.len() <= 3
        {
            let (Some((left_c, _)), Some((right_c, _))) = (&left_resolved, &right_resolved) else {
                continue;
            };
            if left_c.terms.len() != 1 || right_c.terms.len() != 1 {
                continue;
            }
        }

        let adj_score = boundary_adjacency_score(
            &matched.token.key,
            left_resolved.as_ref().map(|(c, _)| c.term.as_str()),
            right_resolved.as_ref().map(|(c, _)| c.term.as_str()),
        );
        let adjacency_corroborated = adj_score >= 1.5;

        // A 2-letter lowercase span (`id`, `os`, `it`, `ui`) is a single transposition or missing
        // letter away from a Mandarin syllable (`di` -> `id`, `luosi` -> `luos`). Without an
        // exact whole-pinyin boundary reading, require either context repetition or strong
        // corpus adjacency (`>= 1.5`, e.g. `ipdizhi` -> `IP地址`) so `typo_repair` can repair
        // genuine 1-edit Chinese typos (`idliuranliaoyou` -> `低硫燃料油`, `meiluoschubanleta` ->
        // `梅洛斯出版了他`).
        if !readable_as_exact_pinyin
            && !matched.context_repeated
            && !adjacency_corroborated
            && matched.token.key.len() < 3
        {
            continue;
        }

        let left_term = left_resolved
            .as_ref()
            .map_or("", |(c, _)| c.term.as_str());
        let right_term = right_resolved
            .as_ref()
            .map_or("", |(c, _)| c.term.as_str());
        let surface = format!("{left_term}{}{right_term}", matched.token.surface);
        if !surfaces.insert(surface.clone()) {
            continue;
        }

        let stable_reading = format!(
            "mixed:{}:{}-{}:{}",
            raw_input, matched.start, matched.end, matched.token.key
        );
        let left_syllables = left_resolved
            .as_ref()
            .map_or(0, |(c, _)| c.pinyin.split_ascii_whitespace().count());
        let right_syllables = right_resolved
            .as_ref()
            .map_or(0, |(c, _)| c.pinyin.split_ascii_whitespace().count());
        let covered_syllables = left_resolved
            .as_ref()
            .map_or(0, |(c, _)| c.lexical_coverage.covered_syllables)
            .saturating_add(
                right_resolved
                    .as_ref()
                    .map_or(0, |(c, _)| c.lexical_coverage.covered_syllables),
            );
        let total_syllables = left_syllables
            .saturating_add(right_syllables)
            .saturating_add(1);
        let weight = left_resolved.as_ref().map_or(0.0, |(_, s)| *s)
            + right_resolved.as_ref().map_or(0.0, |(_, s)| *s)
            + f32::from(matched.token.priority) / 10.0
            + adj_score.max(0.0) * 0.5;

        let mut terms = Vec::with_capacity(3);
        let mut term_pinyin = Vec::with_capacity(3);
        if let Some((left_c, _)) = &left_resolved {
            terms.push(left_c.term.clone());
            term_pinyin.push(left_c.pinyin.clone());
        }
        terms.push(matched.token.surface.clone());
        term_pinyin.push(format!("<ascii:{}>", matched.token.key));
        if let Some((right_c, _)) = &right_resolved {
            terms.push(right_c.term.clone());
            term_pinyin.push(right_c.pinyin.clone());
        }

        let prefix_choice = if !readable_as_exact_pinyin && !right_raw.is_empty() {
            let prefix_surface = format!("{left_term}{}", matched.token.surface);
            let prefix_reading = format!(
                "mixed-prefix:{}:0-{}:{}",
                &raw_input[..matched.end],
                matched.end,
                matched.token.key
            );
            Some(ProductDecodeCandidate {
                candidate: Candidate {
                    stable_id: stable_candidate_id(&prefix_surface, &prefix_reading),
                    term: prefix_surface,
                    pinyin: prefix_reading,
                    weight: weight * 0.5,
                    score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
                    source_role: LexiconLayerRole::RecallOnly,
                    lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                        covered_syllables: left_syllables.saturating_add(1),
                        total_syllables: left_syllables.saturating_add(1),
                    },
                    terms: terms[..terms.len() - 1].to_vec(),
                    term_pinyin: term_pinyin[..term_pinyin.len() - 1].to_vec(),
                },
                consumed_input_bytes: matched.end,
            })
        } else {
            None
        };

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
            terms,
            term_pinyin,
        };
        generated.push(GeneratedMixedCandidate {
            choice: ProductDecodeCandidate {
                candidate,
                consumed_input_bytes: raw_input.len(),
            },
            prefix_choice,
            context_repeated: matched.context_repeated,
            cased_continuation: false,
            adjacency_corroborated,
            token_start: matched.start,
            token_end: matched.end,
            token: matched.token.clone(),
            second_token: None,
        });
        if generated.len() >= 3 {
            break;
        }
    }

    // 4. Multi-token paths (`<ZH?> + <EN_1> + <ZH> + <EN_2> + <ZH?>`) when the whole input is not
    // 0-edit pure Chinese pinyin (for example `conggithubxiazaiapi` -> `从GitHub下载API`, where
    // single-token splitting otherwise misreads `xiazaiapi` as `下在阿皮`).
    let had_single_token = !generated.is_empty();
    if !readable_as_exact_pinyin && spans.len() >= 2 {
        let pair_spans: Vec<&TokenMatch> = spans
            .iter()
            .filter(|m| {
                m.context_repeated
                    || m.token.tier == EnglishTokenTier::Strong
                    || (!had_single_token
                        && m.token.tier == EnglishTokenTier::Technical
                        && m.token.priority >= 64)
            })
            .take(MAX_PAIR_TOKEN_SPANS)
            .collect();
        'pairs: for (i, first) in pair_spans.iter().enumerate() {
            for second in pair_spans.iter().skip(i + 1) {
                let (left_tok, right_tok) = if first.end < second.start {
                    (*first, *second)
                } else if second.end < first.start {
                    (*second, *first)
                } else {
                    continue;
                };
                let seg0 = &raw_input[..left_tok.start];
                let seg1 = &raw_input[left_tok.end..right_tok.start];
                let seg2 = &raw_input[right_tok.end..];
                if seg1.is_empty()
                    || (!seg0.is_empty() && !request.exact(seg0)?)
                    || !request.exact(seg1)?
                    || (!seg2.is_empty() && !request.exact(seg2)?)
                {
                    continue;
                }
                let c0 = if seg0.is_empty() {
                    None
                } else {
                    let Some(r) = request.island_with_policy(
                        seg0,
                        1,
                        false,
                        &full_left_context,
                        None,
                        Some(left_tok.token.key.as_str()),
                        associations,
                    )?
                    else {
                        continue;
                    };
                    Some(r)
                };
                let Some(c1) = request.island_with_policy(
                    seg1,
                    1,
                    false,
                    "",
                    Some(left_tok.token.key.as_str()),
                    Some(right_tok.token.key.as_str()),
                    associations,
                )?
                else {
                    continue;
                };
                let c2 = if seg2.is_empty() {
                    None
                } else {
                    let Some(r) = request.island_with_policy(
                        seg2,
                        1,
                        false,
                        "",
                        Some(right_tok.token.key.as_str()),
                        None,
                        associations,
                    )?
                    else {
                        continue;
                    };
                    Some(r)
                };
                let t0 = c0.as_ref().map_or("", |(c, _)| c.term.as_str());
                let t2 = c2.as_ref().map_or("", |(c, _)| c.term.as_str());
                let surface = format!(
                    "{t0}{}{}{}{t2}",
                    left_tok.token.surface, c1.0.term, right_tok.token.surface
                );
                if !surfaces.insert(surface.clone()) {
                    continue;
                }
                let stable_reading = format!(
                    "mixed2:{}:{}-{}:{}:{}-{}:{}",
                    raw_input,
                    left_tok.start,
                    left_tok.end,
                    left_tok.token.key,
                    right_tok.start,
                    right_tok.end,
                    right_tok.token.key
                );
                let mut terms = Vec::with_capacity(5);
                let mut term_pinyin = Vec::with_capacity(5);
                let mut total_syls = 2_usize;
                let mut covered_syls = 0_usize;
                let mut weight =
                    f32::from(left_tok.token.priority + right_tok.token.priority) / 10.0 + c1.1;
                if let Some((c, s)) = &c0 {
                    total_syls += c.pinyin.split_ascii_whitespace().count();
                    covered_syls += c.lexical_coverage.covered_syllables;
                    weight += *s;
                    terms.push(c.term.clone());
                    term_pinyin.push(c.pinyin.clone());
                }
                terms.push(left_tok.token.surface.clone());
                term_pinyin.push(format!("<ascii:{}>", left_tok.token.key));
                total_syls += c1.0.pinyin.split_ascii_whitespace().count();
                covered_syls += c1.0.lexical_coverage.covered_syllables;
                terms.push(c1.0.term.clone());
                term_pinyin.push(c1.0.pinyin.clone());
                terms.push(right_tok.token.surface.clone());
                term_pinyin.push(format!("<ascii:{}>", right_tok.token.key));
                if let Some((c, s)) = &c2 {
                    total_syls += c.pinyin.split_ascii_whitespace().count();
                    covered_syls += c.lexical_coverage.covered_syllables;
                    weight += *s;
                    terms.push(c.term.clone());
                    term_pinyin.push(c.pinyin.clone());
                }
                let first_prefix_surface = format!("{t0}{}", left_tok.token.surface);
                let first_prefix_reading = format!(
                    "mixed-prefix:{}:0-{}:{}",
                    &raw_input[..left_tok.end],
                    left_tok.end,
                    left_tok.token.key
                );
                let prefix_term_count = usize::from(c0.is_some()) + 1;
                let prefix_covered_syls =
                    c0.as_ref().map_or(0, |(c, _)| c.lexical_coverage.covered_syllables) + 1;
                let prefix_total_syls = c0
                    .as_ref()
                    .map_or(0, |(c, _)| c.pinyin.split_ascii_whitespace().count())
                    + 1;
                let prefix_choice = Some(ProductDecodeCandidate {
                    candidate: Candidate {
                        stable_id: stable_candidate_id(&first_prefix_surface, &first_prefix_reading),
                        term: first_prefix_surface,
                        pinyin: first_prefix_reading,
                        weight: weight * 0.5,
                        score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
                        source_role: LexiconLayerRole::RecallOnly,
                        lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                            covered_syllables: prefix_covered_syls,
                            total_syllables: prefix_total_syls,
                        },
                        terms: terms[..prefix_term_count].to_vec(),
                        term_pinyin: term_pinyin[..prefix_term_count].to_vec(),
                    },
                    consumed_input_bytes: left_tok.end,
                });
                let candidate = Candidate {
                    stable_id: stable_candidate_id(&surface, &stable_reading),
                    term: surface,
                    pinyin: stable_reading,
                    weight,
                    score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
                    source_role: LexiconLayerRole::RecallOnly,
                    lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                        covered_syllables: covered_syls,
                        total_syllables: total_syls,
                    },
                    terms,
                    term_pinyin,
                };
                generated.push(GeneratedMixedCandidate {
                    choice: ProductDecodeCandidate {
                        candidate,
                        consumed_input_bytes: raw_input.len(),
                    },
                    prefix_choice,
                    context_repeated: left_tok.context_repeated || right_tok.context_repeated,
                    cased_continuation: false,
                    adjacency_corroborated: true,
                    token_start: left_tok.start,
                    token_end: right_tok.end,
                    token: left_tok.token.clone(),
                    second_token: Some(right_tok.token.clone()),
                });
                break 'pairs;
            }
        }
    }

    Ok(generated)
}

#[allow(clippy::too_many_arguments)]
fn generate_cased_continuations(
    tokens: &EnglishTokenLexicon,
    associations: &EnglishTokenAssociations,
    request: &mut MixedEnglishRequest<'_>,
    ascii_tail: &str,
    raw_input: &str,
    readable_raw: bool,
    surfaces: &mut BTreeSet<String>,
    generated: &mut Vec<GeneratedMixedCandidate>,
) -> io::Result<()> {
    // Both `ime-core` (Windows) and `DesktopInputSession` (macOS) only lock uppercase ASCII into
    // `converted_prefix` before transitioning back to lowercase `raw_input`. A prefix ending in a
    // lowercase ASCII letter (`把GitHub`, `下载App`) comes from an already-selected mixed segment
    // and must never swallow the next Chinese syllable (`App` + `le` != `Apple` for `了`).
    if !ascii_tail.bytes().all(|b| b.is_ascii_alphabetic())
        || !ascii_tail.chars().next_back().is_some_and(char::is_uppercase)
    {
        return Ok(());
    }
    let lower_prefix = ascii_tail.to_ascii_lowercase();
    let max_k = raw_input
        .len()
        .min(tokens.maximum_key_bytes.saturating_sub(lower_prefix.len()));
    let allow_loose_case =
        !readable_raw && (ascii_tail.len() == 1 || ascii_tail.chars().any(char::is_lowercase));

    for k in (1..=max_k).rev() {
        let raw_head = &raw_input[..k];
        let right_raw = &raw_input[k..];
        if !right_raw.is_empty() && !request.exact(right_raw)? {
            continue;
        }
        let combined_lower = format!("{lower_prefix}{raw_head}");
        let typed_cased = format!("{ascii_tail}{raw_head}");
        for token in tokens.tokens(&combined_lower) {
            if token.tier != EnglishTokenTier::Strong
                && !(token.tier == EnglishTokenTier::Technical && token.priority >= 64)
            {
                continue;
            }
            let exact_case = token.surface == typed_cased;
            if !exact_case && !allow_loose_case {
                continue;
            }
            let right_resolved = if right_raw.is_empty() {
                None
            } else {
                let Some(res) = request.island_with_policy(
                    right_raw,
                    1,
                    false,
                    "",
                    Some(token.key.as_str()),
                    None,
                    associations,
                )?
                else {
                    continue;
                };
                Some(res)
            };
            let right_term = right_resolved.as_ref().map_or("", |(c, _)| c.term.as_str());
            let surface = format!("{raw_head}{right_term}");
            if !surfaces.insert(surface.clone()) {
                continue;
            }
            let stable_reading = format!("mixed-cased:{ascii_tail}:{raw_input}:0-{k}:{}", token.key);
            let right_syls = right_resolved
                .as_ref()
                .map_or(0, |(c, _)| c.pinyin.split_ascii_whitespace().count());
            let weight = 25.0
                + f32::from(token.priority) / 5.0
                + right_resolved.as_ref().map_or(0.0, |(_, s)| *s);
            let mut terms = vec![raw_head.to_owned()];
            let mut term_pinyin = vec![format!("<ascii-tail:{}>", token.key)];
            if let Some((rc, _)) = &right_resolved {
                terms.push(rc.term.clone());
                term_pinyin.push(rc.pinyin.clone());
            }
            let candidate = Candidate {
                stable_id: stable_candidate_id(&surface, &stable_reading),
                term: surface,
                pinyin: stable_reading,
                weight,
                score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::RecallOnly,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: right_syls.saturating_add(1),
                    total_syllables: right_syls.saturating_add(1),
                },
                terms,
                term_pinyin,
            };
            generated.push(GeneratedMixedCandidate {
                choice: ProductDecodeCandidate {
                    candidate,
                    consumed_input_bytes: raw_input.len(),
                },
                prefix_choice: None,
                token: token.clone(),
                second_token: None,
                context_repeated: false,
                cased_continuation: true,
                adjacency_corroborated: true,
                token_start: 0,
                token_end: k,
            });
            return Ok(());
        }
    }

    // Mid-token prefix protection: when typing `baOpen` on the way to `baOpenAI`
    // (`converted_prefix = "把O"`, `raw_input = "pen"`), offer `"pen"` ahead of `"喷"` so the
    // next uppercase letter `'A'` locks `"把OpenA"` instead of `"把O喷A"`.
    let typed_prefix = format!("{ascii_tail}{raw_input}");
    if raw_input.len() <= 16
        && tokens.has_exact_case_token_prefix(&typed_prefix)
        && surfaces.insert(raw_input.to_owned())
    {
        let stable_reading = format!("mixed-cased-prefix:{ascii_tail}:{raw_input}");
        let candidate = Candidate {
            stable_id: stable_candidate_id(raw_input, &stable_reading),
            term: raw_input.to_owned(),
            pinyin: stable_reading,
            weight: 30.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::RecallOnly,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 1,
                total_syllables: 1,
            },
            terms: vec![raw_input.to_owned()],
            term_pinyin: vec![format!("<ascii-prefix:{}>", typed_prefix.to_ascii_lowercase())],
        };
        generated.push(GeneratedMixedCandidate {
            choice: ProductDecodeCandidate {
                candidate,
                consumed_input_bytes: raw_input.len(),
            },
            prefix_choice: None,
            token: EnglishToken {
                key: typed_prefix.to_ascii_lowercase(),
                surface: typed_prefix,
                tier: EnglishTokenTier::Strong,
                priority: 95,
            },
            second_token: None,
            context_repeated: false,
            cased_continuation: true,
            adjacency_corroborated: true,
            token_start: 0,
            token_end: raw_input.len(),
        });
    }

    Ok(())
}

fn collect_token_matches(
    tokens: &EnglishTokenLexicon,
    raw_input: &str,
    full_left_context: &str,
    readable_as_exact_pinyin: bool,
) -> Vec<TokenMatch> {
    let n = raw_input.len();
    let mut matches = Vec::<TokenMatch>::new();
    for start in 0..n.saturating_sub(1) {
        if start == 1 {
            // A 1-byte Chinese prefix can only be `a`, `e`, or `o`.
            if !matches!(raw_input.as_bytes()[0], b'a' | b'e' | b'o') {
                continue;
            }
        }
        tokens.scan_from(raw_input, start, n, |end, bucket| {
            if n - end == 1 && !matches!(raw_input.as_bytes()[end], b'a' | b'e' | b'o') {
                return;
            }
            for token in bucket {
                let context_repeated = context_contains_ascii_token(full_left_context, &token.key);
                let min_bytes = if context_repeated && token.tier == EnglishTokenTier::Core {
                    3
                } else {
                    token.tier.minimum_key_bytes()
                };
                if token.key.len() < min_bytes {
                    continue;
                }
                // Never treat an unfinished Mandarin syllable tail (`womenzh`, `womenai`) as a
                // trailing English token unless context already mentions it.
                if start > 0
                    && end == n
                    && !context_repeated
                    && is_mandarin_syllable_prefix(&token.key)
                {
                    continue;
                }

                let general_structural_recall = token.key.len() >= 5
                    && n >= 14
                    && start >= 4
                    && n.saturating_sub(end) >= 4;

                let admitted = if context_repeated {
                    true
                } else if readable_as_exact_pinyin {
                    // Regime B: keep existing conservative recall rules.
                    start >= 2
                        && n.saturating_sub(end) >= 2
                        && (token.tier == EnglishTokenTier::Strong
                            || (token.tier == EnglishTokenTier::Technical
                                && token.priority >= 70)
                            || general_structural_recall)
                } else {
                    // Regime A: input is not segmentable as 0-edit pure Chinese pinyin.
                    match token.tier {
                        EnglishTokenTier::Strong => true,
                        EnglishTokenTier::Technical => {
                            (token.priority >= 64 && token.key.len() >= 3)
                                || general_structural_recall
                        }
                        EnglishTokenTier::Core => {
                            general_structural_recall
                                || (start == 0 && end == n && token.key.len() >= 5)
                        }
                    }
                };
                if !admitted {
                    continue;
                }
                matches.push(TokenMatch {
                    start,
                    end,
                    token: token.clone(),
                    context_repeated,
                });
                // Only the top-priority surface of a given `(start, end, key)` participates.
                break;
            }
        });
    }
    matches.sort_by(|left, right| {
        right
            .context_repeated
            .cmp(&left.context_repeated)
            .then_with(|| right.token.tier.cmp(&left.token.tier))
            .then_with(|| (right.end - right.start).cmp(&(left.end - left.start)))
            .then_with(|| right.token.priority.cmp(&left.token.priority))
            .then_with(|| left.start.cmp(&right.start))
            .then_with(|| left.token.surface.cmp(&right.token.surface))
    });
    matches.truncate(MAX_SINGLE_TOKEN_SPANS);
    matches
}

fn boundary_adjacency_score(
    token_key: &str,
    left_term: Option<&str>,
    right_term: Option<&str>,
) -> f32 {
    let mut total = 0.0_f32;
    if let Some(left) = left_term
        && let Some(ch) = left.chars().next_back()
        && let Some(score) = crate::ascii_adjacency::before_token_score(token_key, ch)
    {
        total += score;
    }
    if let Some(right) = right_term
        && let Some(ch) = right.chars().next()
        && let Some(score) = crate::ascii_adjacency::after_token_score(token_key, ch)
    {
        total += score;
    }
    total
}

fn is_exact_pinyin_island(lexicon: &Lexicon, raw: &str) -> io::Result<bool> {
    match lexicon.segment(raw, 1) {
        Ok(paths) => Ok(!paths.is_empty()),
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => Ok(false),
        Err(error) => Err(error),
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_chinese_island(
    lexicon: &Lexicon,
    raw: &str,
    min_syllables: usize,
    require_coverage: bool,
    left_context: &str,
    left_token: Option<&str>,
    right_token: Option<&str>,
    associations: Option<&EnglishTokenAssociations>,
    lm_scorer: Option<MixedLanguageScorer<'_>>,
) -> io::Result<Option<(Candidate, f32)>> {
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
    let coherent = resolution
        .candidates
        .into_iter()
        .filter(|candidate| {
            let total = candidate.pinyin.split_ascii_whitespace().count();
            total >= min_syllables
                && candidate.source_role.is_trusted()
                && candidate.term.chars().all(is_cjk)
                && candidate_reading_matches_raw_pinyin(candidate, raw)
                && (!require_coverage
                    || total < 2
                    || candidate
                        .lexical_coverage
                        .covered_syllables
                        .saturating_mul(3)
                        >= candidate.lexical_coverage.total_syllables.saturating_mul(2))
        })
        .collect::<Vec<_>>();
    if coherent.is_empty() {
        return Ok(None);
    }

    let lm_history = if left_token.is_none() {
        left_context
    } else {
        ""
    };
    let score_candidate = |candidate: &Candidate| -> f32 {
        let total = candidate.pinyin.split_ascii_whitespace().count();
        let base_ln = (candidate.base_log_score() as f32).max(0.0);
        let assoc = associations.map_or(0.0, |assoc_table| {
            let left_a = left_token
                .map_or(0, |key| assoc_table.candidate_score(key, &candidate.term))
                as f32;
            let right_a = right_token
                .map_or(0, |key| assoc_table.candidate_score(key, &candidate.term))
                as f32;
            (left_a + right_a) * 0.02
        });
        let adj_before = right_token
            .and_then(|key| {
                candidate
                    .term
                    .chars()
                    .next_back()
                    .and_then(|ch| crate::ascii_adjacency::before_token_score(key, ch))
            })
            .unwrap_or(0.0);
        let adj_after = left_token
            .and_then(|key| {
                candidate
                    .term
                    .chars()
                    .next()
                    .and_then(|ch| crate::ascii_adjacency::after_token_score(key, ch))
            })
            .unwrap_or(0.0);
        let standalone = if total == 1 {
            let entry_weight_ln = match candidate.score_kind {
                ime_lexicon::CandidateScoreKind::LexiconFrequency => {
                    candidate.weight.max(0.0001).ln()
                }
                ime_lexicon::CandidateScoreKind::DecoderLogScore => candidate.weight + 12.0,
            };
            candidate.term.chars().next().map_or(0.0, |ch| {
                crate::standalone_characters::standalone_non_particle_bonus(ch, entry_weight_ln)
            })
        } else {
            0.0
        };
        let lm_lp = if total == 1 {
            lm_scorer.and_then(|scorer| scorer(lm_history, &candidate.term))
        } else {
            None
        };
        let lex_component = if lm_lp.is_some() && total == 1 {
            0.65 * base_ln
        } else {
            base_ln
        };
        lex_component
            + 1.5 * standalone
            + assoc
            + 0.65 * (adj_before + adj_after)
            + 0.65 * lm_lp.unwrap_or(0.0)
    };

    let mut best: Option<(Candidate, f32)> = None;
    for candidate in coherent {
        let sc = score_candidate(&candidate);
        if best
            .as_ref()
            .is_none_or(|(_, best_sc)| sc.total_cmp(best_sc).is_gt())
        {
            best = Some((candidate, sc));
        }
    }
    Ok(best)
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
            "ai\tAI\tstrong\t100\tpolicy\napi\tAPI\tstrong\t98\tpolicy\ngithub\tGitHub\tstrong\t92\tpolicy\ndocker\tDocker\tstrong\t88\tpolicy\nrust\tRust\tstrong\t88\tpolicy\nopenai\tOpenAI\tstrong\t96\tpolicy\nsql\tSQL\tstrong\t94\tpolicy\nid\tID\tstrong\t86\tpolicy\nppt\tPPT\ttechnical\t78\textended\nmacos\tmacOS\ttechnical\t64\textended\nmodel\tmodel\tcore\t30\tcore\n",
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
            ("把", "ba", 3_800_000.0),
            ("吧", "ba", 2_400_000.0),
            ("在", "zai", 19_000_000.0),
            ("从", "cong", 4_000_000.0),
            ("用", "yong", 11_000_000.0),
            ("做", "zuo", 3_200_000.0),
            ("喷", "pen", 50_000.0),
            ("上", "shang", 6_000.0),
            ("上的", "shang de", 500_000.0),
            ("东西", "dong xi", 800_000.0),
            ("下载", "xia zai", 600_000.0),
            ("下来", "xia lai", 700_000.0),
            ("写", "xie", 430_000.0),
            ("些", "xie", 1_800_000.0),
            ("程序", "cheng xu", 500_000.0),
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

    fn partial_choice(text: &str, raw: &str, consumed: usize) -> ProductDecodeCandidate {
        let mut choice = chinese_choice(text, &raw[..consumed]);
        choice.consumed_input_bytes = consumed;
        choice
    }

    #[test]
    fn reported_bagithubshangdedongxixiazaixialai_resolves_one_syllable_left_island() {
        let raw = "bagithubshangdedongxixiazaixialai";
        let mut candidates = vec![
            partial_choice("把", raw, 2),
            partial_choice("吧", raw, 2),
        ];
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
        assert!(merged.inserted >= 1);
        assert!(merged.promoted_top1);
        assert!(merged.blocks_mixed_abbreviation);
        assert_eq!(candidates[0].candidate.term, "把GitHub上的东西下载下来");
        assert_eq!(candidates[0].consumed_input_bytes, raw.len());
        assert_eq!(candidates[1].candidate.term, "把GitHub");
        assert_eq!(candidates[1].consumed_input_bytes, "bagithub".len());
    }

    #[test]
    fn supports_leading_trailing_standalone_two_token_and_single_syllable_both_sides() {
        let tokens = test_tokens();
        let assoc = test_associations();
        let lexicon = test_lexicon();

        // `<ZH(1)> + <EN> + <ZH(1)>`: zaigithubshang -> 在GitHub上
        let mut zai = vec![partial_choice("在", "zaigithubshang", 3)];
        merge_mixed_english_candidates(&tokens, &assoc, &lexicon, "zaigithubshang", "", 8, &mut zai)
            .unwrap();
        assert_eq!(zai[0].candidate.term, "在GitHub上");

        // `<ZH> + <EN>` progressive typing: bagithub -> 把GitHub, zuoppt -> 做PPT
        let mut bagh = vec![partial_choice("把", "bagithub", 2)];
        merge_mixed_english_candidates(&tokens, &assoc, &lexicon, "bagithub", "", 8, &mut bagh)
            .unwrap();
        assert_eq!(bagh[0].candidate.term, "把GitHub");

        let mut ppt = vec![partial_choice("做", "zuoppt", 3)];
        merge_mixed_english_candidates(&tokens, &assoc, &lexicon, "zuoppt", "", 8, &mut ppt)
            .unwrap();
        assert_eq!(ppt[0].candidate.term, "做PPT");

        // `<EN> + <ZH>`: githubshangdedongxi -> GitHub上的东西 (plus GitHub prefix)
        let mut lead = Vec::new();
        merge_mixed_english_candidates(
            &tokens,
            &assoc,
            &lexicon,
            "githubshangdedongxi",
            "",
            8,
            &mut lead,
        )
        .unwrap();
        assert_eq!(lead[0].candidate.term, "GitHub上的东西");
        assert_eq!(lead[1].candidate.term, "GitHub");
        assert_eq!(lead[1].consumed_input_bytes, 6);

        // Standalone `<EN>`: github -> GitHub
        let mut alone = Vec::new();
        merge_mixed_english_candidates(&tokens, &assoc, &lexicon, "github", "", 8, &mut alone)
            .unwrap();
        assert_eq!(alone[0].candidate.term, "GitHub");

        // Extended technical tier (priority 64): zaimacosshang -> 在macOS上
        let mut mac = vec![partial_choice("在", "zaimacosshang", 3)];
        merge_mixed_english_candidates(&tokens, &assoc, &lexicon, "zaimacosshang", "", 8, &mut mac)
            .unwrap();
        assert_eq!(mac[0].candidate.term, "在macOS上");

        // Two English tokens: conggithubxiazaiapi -> 从GitHub下载API
        let mut two = vec![partial_choice("从", "conggithubxiazaiapi", 4)];
        merge_mixed_english_candidates(
            &tokens,
            &assoc,
            &lexicon,
            "conggithubxiazaiapi",
            "",
            8,
            &mut two,
        )
        .unwrap();
        assert_eq!(two[0].candidate.term, "从GitHub下载API");
    }

    #[test]
    fn cased_continuation_completes_camelcase_and_protects_mid_token_prefix() {
        let tokens = test_tokens();
        let assoc = test_associations();
        let lexicon = test_lexicon();

        // `baGitHubshangdedongxi`: converted_prefix = "把GitH", raw = "ubshangdedongxi"
        let mut req = MixedEnglishRequest::with_context(&lexicon, "", "把GitH", None);
        let mut cands = Vec::new();
        merge_mixed_english_cached(
            &tokens,
            &assoc,
            &mut req,
            "ubshangdedongxi",
            "",
            None,
            8,
            &mut cands,
        )
        .unwrap();
        assert_eq!(cands[0].candidate.term, "ub上的东西");

        // `baOpen` on the way to `baOpenAI`: converted_prefix = "把O", raw = "pen"
        let mut req_open = MixedEnglishRequest::with_context(&lexicon, "", "把O", None);
        let mut pen_cands = vec![chinese_choice("喷", "pen")];
        merge_mixed_english_cached(
            &tokens,
            &assoc,
            &mut req_open,
            "pen",
            "",
            None,
            8,
            &mut pen_cands,
        )
        .unwrap();
        assert_eq!(pen_cands[0].candidate.term, "pen");

        // All-uppercase acronym `进入AI` + valid Chinese `shidai` must NOT merge into English.
        let mut req_ai = MixedEnglishRequest::with_context(&lexicon, "", "进入AI", None);
        let mut shidai = vec![chinese_choice("时代", "shidai")];
        let res = merge_mixed_english_cached(
            &tokens,
            &assoc,
            &mut req_ai,
            "shidai",
            "",
            None,
            8,
            &mut shidai,
        )
        .unwrap();
        assert_eq!(res.inserted, 0);
        assert_eq!(shidai[0].candidate.term, "时代");

        // An already-selected prefix ending in lowercase (`下载App` + `le`) must NOT swallow `了`.
        let apple_tokens =
            EnglishTokenLexicon::parse("apple\tApple\ttechnical\t64\textended\n").unwrap();
        let mut req_app = MixedEnglishRequest::with_context(&lexicon, "", "下载App", None);
        let mut le = vec![chinese_choice("了", "le")];
        let res_app = merge_mixed_english_cached(
            &apple_tokens,
            &assoc,
            &mut req_app,
            "le",
            "",
            None,
            8,
            &mut le,
        )
        .unwrap();
        assert_eq!(res_app.inserted, 0);
        assert_eq!(le[0].candidate.term, "了");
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
                None,
                64,
                &mut actual,
            )
            .unwrap();
            assert_eq!(cached, first);
            assert_eq!(actual, expected);
        }
        assert_eq!(request.generated.len(), 3);
        assert!(request.islands.len() <= 48 && request.exact.len() <= 48);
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

    #[test]
    fn lm_disambiguates_one_syllable_verb_and_protects_completions_and_syllable_prefixes() {
        let tokens = EnglishTokenLexicon::parse(
            "sql\tSQL\tstrong\t94\tpolicy\nai\tAI\tstrong\t100\tpolicy\nchaos\tchaos\tcore\t30\tcore\n",
        )
        .unwrap();
        let assoc = test_associations();
        let lexicon = test_lexicon();

        // LM prefers clause-initial verb `写` over bound `些` in `xiesql` -> `写SQL`.
        let scorer = |_history: &str, text: &str| -> Option<f32> {
            match text {
                "写" => Some(-5.8),
                "些" => Some(-11.5),
                _ => Some(-8.0),
            }
        };
        let mut req = MixedEnglishRequest::with_context(&lexicon, "", "", Some(&scorer));
        let mut xie_cands = vec![partial_choice("些", "xiesql", 3)];
        merge_mixed_english_cached(&tokens, &assoc, &mut req, "xiesql", "", None, 8, &mut xie_cands)
            .unwrap();
        assert_eq!(xie_cands[0].candidate.term, "写SQL");

        // Unfinished Mandarin syllable prefix at tail (`woai`) is not turned into trailing `AI`.
        let mut woai = vec![chinese_choice("我爱", "woai")];
        let res_woai =
            merge_mixed_english_candidates(&tokens, &assoc, &lexicon, "woai", "", 8, &mut woai)
                .unwrap();
        assert_eq!(res_woai.inserted, 0);
        assert_eq!(woai[0].candidate.term, "我爱");

        // Active 0-edit Chinese word completion (`chaos` -> `超市`) is never displaced by a
        // lowercase Core dictionary word.
        let completion_res = CandidateResolution {
            kind: CandidateResolutionKind::Completion,
            consumed_input_bytes: "chaos".len(),
            correction_cost: 0,
            correction_count: 0,
            correction: None,
            candidates: vec![chinese_choice("超市", "chaos").candidate],
        };
        let mut req_comp = MixedEnglishRequest::new(&lexicon);
        let mut comp_cands = vec![chinese_choice("超市", "chaos")];
        let res_comp = merge_mixed_english_cached(
            &tokens,
            &assoc,
            &mut req_comp,
            "chaos",
            "",
            Some(&completion_res),
            8,
            &mut comp_cands,
        )
        .unwrap();
        assert_eq!(res_comp.inserted, 0);
        assert_eq!(comp_cands[0].candidate.term, "超市");
    }
}
