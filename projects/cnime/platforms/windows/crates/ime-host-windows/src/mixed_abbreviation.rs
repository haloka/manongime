//! Mixed Quanpin/Jianpin and multi-word Jianpin lattice decoder.
//!
//! Covers inputs that combine full syllables, retroflex digraph initials (`zh`, `ch`, `sh`),
//! and single-letter initials across multiple words (`shoujjzd` -> 手机就知道, `zhongyz` -> 终于长,
//! `wmen` -> 我们, `zgren` -> 中国人, `nihaosj` / `nhsj` -> 你好世界). Activated only when
//! exact whole-input decoding and whole-key abbreviation lookup fail or stall.

use ime_lexicon::{
    Candidate, CandidateResolution, CandidateResolutionKind, CandidateScoreKind,
    DecodedLexicalCoverage, Lexicon, LexiconLayerRole, MAX_ABBREVIATION_KEY_CANDIDATES,
    stable_candidate_id,
};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::atomic::AtomicBool;

/// `CNIME_TEST_MIXED_ABBREVIATION_OFF` on an isolated test endpoint: disables mixed
/// Quanpin/Jianpin and multi-word Jianpin lattice fallback.
pub(crate) static MIXED_ABBREVIATION_OFF: AtomicBool = AtomicBool::new(false);

const MIN_INPUT_BYTES: usize = 3;
const MAX_INPUT_BYTES: usize = 24;
const MIN_TOKENS: usize = 2;
const MAX_TOKENS: usize = 10;
const MAX_STATES_PER_POS: usize = 8;
const MAX_TOKEN_PATHS: usize = 4;
const MAX_SPAN_TOKENS: usize = 6;
const BEAM_WIDTH: usize = 12;
const MAX_SINGLE_CHAR_EDGES: usize = 12;
const MAX_MULTI_SYL_EDGES: usize = 16;
const MAX_FULL_SYL_EDGES: usize = 12;
const MAX_PREFIX_CANDIDATES: usize = 4;

/// The lexicon decoder's own word reward and cost (ime-lexicon `MULTI_SYLLABLE_REWARD`,
/// `WORD_COST`). Single characters carry their in-word frequency in `system.lexicon` (我 29.6M
/// against 为什么 0.5M), so a smaller reward let chains of single characters beat real words
/// (今天我是没 over 今天为什么; docs/155 review).
const WORD_SPAN_BONUS: f64 = 8.0;
const TERM_TRANSITION_PENALTY: f64 = 12.0;
const LM_WEIGHT: f64 = 1.0;
const ABBR_TOKEN_PENALTY: f64 = 0.6;
const LM_SCORE_TOP_EDGES: usize = 8;
/// How far below the first reading an alternative may score and still be offered.
const ALTERNATIVE_SCORE_MARGIN: f64 = 6.0;

/// All standard toneless Hanyu Pinyin full syllables (sorted ASCII, matching `system.lexicon`
/// plus single-letter zero-initial syllables `a`, `e`, `o`).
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TokenKind {
    Full,
    Digraph(&'static str),
    Initial(u8),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TokenSpan {
    start: usize,
    end: usize,
    kind: TokenKind,
}

impl TokenSpan {
    fn slice(self, raw: &str) -> &str {
        &raw[self.start..self.end]
    }

    fn first_byte(self, raw: &str) -> u8 {
        match self.kind {
            TokenKind::Full => raw.as_bytes()[self.start],
            TokenKind::Digraph(dg) => dg.as_bytes()[0],
            TokenKind::Initial(b) => b,
        }
    }

    fn is_abbr(self) -> bool {
        !matches!(self.kind, TokenKind::Full)
    }

    fn matches(self, raw: &str, syllable: &str) -> bool {
        match self.kind {
            TokenKind::Full => syllable == self.slice(raw),
            TokenKind::Digraph(dg) => syllable.starts_with(dg),
            TokenKind::Initial(b) => syllable.as_bytes().first() == Some(&b),
        }
    }

    fn cache_key(self, raw: &str) -> &str {
        match self.kind {
            TokenKind::Full => self.slice(raw),
            TokenKind::Digraph(dg) => dg,
            TokenKind::Initial(_) => self.slice(raw),
        }
    }
}

#[derive(Clone)]
struct TokenPath {
    tokens: Vec<TokenSpan>,
    abbr_tokens: usize,
    full_bytes: usize,
}

impl TokenPath {
    fn sort_key(&self) -> (usize, usize, usize) {
        (
            self.tokens.len(),
            self.abbr_tokens,
            usize::MAX - self.full_bytes,
        )
    }
}

#[derive(Clone)]
struct Edge {
    term: String,
    pinyin: String,
    weight: f32,
    span_len: usize,
}

#[derive(Clone)]
struct BeamState {
    text: String,
    terms: Vec<String>,
    term_pinyin: Vec<String>,
    lex_sum: f64,
    score: f64,
    abbr_tokens: usize,
    /// Words of two or more syllables that cover at least one typed initial.
    abbreviated_words: usize,
    /// Single characters read from one typed initial alone.
    lone_initials: usize,
}

impl BeamState {
    /// Initials abbreviate words: a reading whose initials mostly stand for lone single
    /// characters is a chain of guesses (rust → 如是他, cargo → 从爱人过哦), not an abbreviation.
    const fn is_word_evidenced(&self) -> bool {
        self.abbreviated_words >= 1 && self.lone_initials <= self.abbreviated_words
    }
}

/// Complete mixed-abbreviation decode together with aligned leading partial words.
pub(crate) struct MixedResolution {
    pub(crate) resolution: CandidateResolution,
    pub(crate) abbr_tokens: usize,
    pub(crate) prefix_candidates: Vec<(Candidate, usize)>,
}

fn allow_boundary_before(raw: &str, pos: usize) -> bool {
    pos == raw.len() || !matches!(raw.as_bytes()[pos], b'i' | b'u' | b'v')
}

fn is_single_full_syllable(lexicon: &Lexicon, slice: &str) -> bool {
    slice.len() >= 2
        && !matches!(slice, "zh" | "ch" | "sh")
        && lexicon
            .segment(slice, 2)
            .is_ok_and(|paths| paths.iter().any(|path| path.len() == 1))
}

fn tokenize_mixed(lexicon: &Lexicon, raw: &str) -> Vec<TokenPath> {
    let n = raw.len();
    let mut is_full = vec![[false; 7]; n];
    for i in 0..n {
        let max_len = (n - i).min(6);
        for len in 2..=max_len {
            is_full[i][len] = is_single_full_syllable(lexicon, &raw[i..i + len]);
        }
    }

    let mut states: Vec<Vec<TokenPath>> = vec![Vec::new(); n + 1];
    states[0].push(TokenPath {
        tokens: Vec::new(),
        abbr_tokens: 0,
        full_bytes: 0,
    });

    for pos in 0..n {
        if states[pos].is_empty() {
            continue;
        }
        let mut here = std::mem::take(&mut states[pos]);
        here.sort_by_key(TokenPath::sort_key);
        here.truncate(MAX_STATES_PER_POS);

        let max_len = (n - pos).min(6);
        let next_bytes = raw.as_bytes();
        for path in &here {
            if path.tokens.len() >= MAX_TOKENS {
                continue;
            }
            for len in (2..=max_len).rev() {
                if is_full[pos][len] && allow_boundary_before(raw, pos + len) {
                    let mut next = path.clone();
                    next.tokens.push(TokenSpan {
                        start: pos,
                        end: pos + len,
                        kind: TokenKind::Full,
                    });
                    next.full_bytes += len;
                    states[pos + len].push(next);
                }
            }
            // a, e and o are complete syllables (啊, 饿, 哦), not only initials.
            if matches!(next_bytes[pos], b'a' | b'e' | b'o') && allow_boundary_before(raw, pos + 1)
            {
                let mut next = path.clone();
                next.tokens.push(TokenSpan {
                    start: pos,
                    end: pos + 1,
                    kind: TokenKind::Full,
                });
                next.full_bytes += 1;
                states[pos + 1].push(next);
            }
            if pos + 2 <= n && allow_boundary_before(raw, pos + 2) {
                let dg = match &raw[pos..pos + 2] {
                    "zh" => Some("zh"),
                    "ch" => Some("ch"),
                    "sh" => Some("sh"),
                    _ => None,
                };
                if let Some(dg) = dg {
                    let mut next = path.clone();
                    next.tokens.push(TokenSpan {
                        start: pos,
                        end: pos + 2,
                        kind: TokenKind::Digraph(dg),
                    });
                    next.abbr_tokens += 1;
                    states[pos + 2].push(next);
                }
            }
            if allow_boundary_before(raw, pos + 1) {
                let b = next_bytes[pos];
                if b.is_ascii_lowercase() && !matches!(b, b'i' | b'u' | b'v') {
                    let mut next = path.clone();
                    next.tokens.push(TokenSpan {
                        start: pos,
                        end: pos + 1,
                        kind: TokenKind::Initial(b),
                    });
                    next.abbr_tokens += 1;
                    states[pos + 1].push(next);
                }
            }
        }
    }

    let mut done = std::mem::take(&mut states[n]);
    done.retain(|p| (MIN_TOKENS..=MAX_TOKENS).contains(&p.tokens.len()) && p.abbr_tokens >= 1);
    done.sort_by_key(TokenPath::sort_key);
    done.truncate(MAX_TOKEN_PATHS);
    done
}

fn matching_syllables(prefix: &str) -> Vec<&'static str> {
    MANDARIN_SYLLABLES
        .iter()
        .copied()
        .filter(|syl| syl.starts_with(prefix))
        .collect()
}

fn push_unique_edges(edges: &mut Vec<Edge>, candidates: impl IntoIterator<Item = Edge>) {
    for edge in candidates {
        if let Some(existing) = edges
            .iter_mut()
            .find(|e| e.term == edge.term && e.pinyin == edge.pinyin)
        {
            if edge.weight > existing.weight {
                existing.weight = edge.weight;
            }
        } else {
            edges.push(edge);
        }
    }
}

fn query_single_token_edges(
    lexicon: &Lexicon,
    raw: &str,
    token: TokenSpan,
    single_cache: &mut HashMap<String, Vec<Edge>>,
) -> io::Result<Vec<Edge>> {
    let key = token.cache_key(raw);
    // The complete syllable a (啊) and the initial a (爱, 安…) share the text "a".
    let cache_id = if token.is_abbr() {
        format!("{key}*")
    } else {
        key.to_owned()
    };
    if let Some(cached) = single_cache.get(&cache_id) {
        return Ok(cached.clone());
    }
    let mut edges = Vec::new();
    match token.kind {
        TokenKind::Full => {
            for candidate in lexicon.query_dictionary_key(key, MAX_FULL_SYL_EDGES)? {
                push_unique_edges(
                    &mut edges,
                    [Edge {
                        term: candidate.term,
                        pinyin: candidate.pinyin,
                        weight: candidate.weight,
                        span_len: 1,
                    }],
                );
            }
        }
        TokenKind::Digraph(_) | TokenKind::Initial(_) => {
            for syl in matching_syllables(key) {
                for candidate in lexicon.query_dictionary_key(syl, 4)? {
                    push_unique_edges(
                        &mut edges,
                        [Edge {
                            term: candidate.term,
                            pinyin: candidate.pinyin,
                            weight: candidate.weight,
                            span_len: 1,
                        }],
                    );
                }
            }
            edges.sort_by(|a, b| b.weight.total_cmp(&a.weight).then_with(|| a.term.cmp(&b.term)));
            edges.truncate(MAX_SINGLE_CHAR_EDGES);
        }
    }
    single_cache.insert(cache_id, edges.clone());
    Ok(edges)
}

fn query_span_edges(
    lexicon: &Lexicon,
    abbreviation_lexicon: Option<&Lexicon>,
    raw: &str,
    span: &[TokenSpan],
    single_cache: &mut HashMap<String, Vec<Edge>>,
) -> io::Result<Vec<Edge>> {
    if span.len() == 1 {
        return query_single_token_edges(lexicon, raw, span[0], single_cache);
    }
    let all_full = span.iter().all(|tok| matches!(tok.kind, TokenKind::Full));
    if all_full {
        let key = span
            .iter()
            .map(|tok| tok.slice(raw))
            .collect::<Vec<_>>()
            .join(" ");
        let edges = lexicon
            .query_dictionary_key(&key, MAX_FULL_SYL_EDGES)?
            .into_iter()
            .map(|c| Edge {
                term: c.term,
                pinyin: c.pinyin,
                weight: c.weight,
                span_len: span.len(),
            })
            .collect();
        return Ok(edges);
    }

    let mut edges = Vec::new();
    if let Some(abbr) = abbreviation_lexicon {
        let init_key = span
            .iter()
            .map(|tok| char::from(tok.first_byte(raw)).to_string())
            .collect::<Vec<_>>()
            .join(" ");
        for c in abbr.query_abbreviation_key(&init_key, MAX_ABBREVIATION_KEY_CANDIDATES)? {
            let syls: Vec<&str> = c.pinyin.split_ascii_whitespace().collect();
            if syls.len() == span.len()
                && span
                    .iter()
                    .zip(&syls)
                    .all(|(tok, syl)| tok.matches(raw, syl))
            {
                push_unique_edges(
                    &mut edges,
                    [Edge {
                        term: c.term,
                        pinyin: c.pinyin,
                        weight: c.weight,
                        span_len: span.len(),
                    }],
                );
                if edges.len() >= MAX_MULTI_SYL_EDGES {
                    break;
                }
            }
        }
    }

    if span.len() == 2 && edges.len() < 4 {
        let full_count = span
            .iter()
            .filter(|tok| matches!(tok.kind, TokenKind::Full))
            .count();
        if full_count == 1 {
            let (full_first, full_syl, abbr_tok) = if matches!(span[0].kind, TokenKind::Full) {
                (true, span[0].slice(raw), span[1])
            } else {
                (false, span[1].slice(raw), span[0])
            };
            let prefix = abbr_tok.cache_key(raw);
            for cand_syl in matching_syllables(prefix) {
                let key = if full_first {
                    format!("{full_syl} {cand_syl}")
                } else {
                    format!("{cand_syl} {full_syl}")
                };
                for c in lexicon.query_dictionary_key(&key, 4)? {
                    push_unique_edges(
                        &mut edges,
                        [Edge {
                            term: c.term,
                            pinyin: c.pinyin,
                            weight: c.weight,
                            span_len: 2,
                        }],
                    );
                }
            }
        }
    }

    edges.sort_by(|a, b| b.weight.total_cmp(&a.weight).then_with(|| a.term.cmp(&b.term)));
    edges.truncate(MAX_MULTI_SYL_EDGES);
    Ok(edges)
}

fn edge_lex_score(edge: &Edge, span_abbr_tokens: usize) -> f64 {
    let weight_ln = f64::from(edge.weight.max(1.0)).ln();
    let multi_bonus = if edge.span_len >= 2 {
        WORD_SPAN_BONUS * (edge.span_len - 1) as f64
    } else {
        0.0
    };
    weight_ln - TERM_TRANSITION_PENALTY + multi_bonus
        - ABBR_TOKEN_PENALTY * (span_abbr_tokens as f64)
}

#[allow(clippy::too_many_arguments)]
fn decode_token_path(
    lexicon: &Lexicon,
    abbreviation_lexicon: Option<&Lexicon>,
    raw: &str,
    tokens: &[TokenSpan],
    context: &str,
    language_scorer: &mut Option<&mut dyn FnMut(&str, &str) -> (f64, bool)>,
    single_cache: &mut HashMap<String, Vec<Edge>>,
    lm_cache: &mut HashMap<String, f64>,
    beam_out: &mut Vec<BeamState>,
    prefix_out: &mut Vec<(Candidate, usize)>,
) -> io::Result<()> {
    let t_len = tokens.len();
    let mut lattice: Vec<Vec<(usize, Vec<Edge>, usize)>> = vec![Vec::new(); t_len];
    for start in 0..t_len {
        let max_end = t_len.min(start + MAX_SPAN_TOKENS);
        for end in (start + 1)..=max_end {
            let span = &tokens[start..end];
            let edges = query_span_edges(lexicon, abbreviation_lexicon, raw, span, single_cache)?;
            if !edges.is_empty() {
                if start == 0 && end < t_len && end >= 2 {
                    let consumed = tokens[end - 1].end;
                    for edge in edges.iter().take(4) {
                        let candidate = Candidate {
                            stable_id: stable_candidate_id(&edge.term, &edge.pinyin),
                            term: edge.term.clone(),
                            pinyin: edge.pinyin.clone(),
                            weight: edge.weight,
                            score_kind: CandidateScoreKind::LexiconFrequency,
                            source_role: LexiconLayerRole::Trusted,
                            lexical_coverage: DecodedLexicalCoverage {
                                covered_syllables: edge.span_len,
                                total_syllables: edge.span_len,
                            },
                            terms: vec![edge.term.clone()],
                            term_pinyin: vec![edge.pinyin.clone()],
                        };
                        prefix_out.push((candidate, consumed));
                    }
                }
                let span_abbr = span.iter().filter(|tok| tok.is_abbr()).count();
                lattice[start].push((end, edges, span_abbr));
            }
        }
    }

    let mut beams: Vec<Vec<BeamState>> = vec![Vec::new(); t_len + 1];
    beams[0].push(BeamState {
        text: String::new(),
        terms: Vec::new(),
        term_pinyin: Vec::new(),
        lex_sum: 0.0,
        score: 0.0,
        abbr_tokens: 0,
        abbreviated_words: 0,
        lone_initials: 0,
    });

    for start in 0..t_len {
        if beams[start].is_empty() || lattice[start].is_empty() {
            continue;
        }
        let here = std::mem::take(&mut beams[start]);
        for (end, edges, span_abbr) in &lattice[start] {
            for prev in &here {
                for edge in edges.iter().take(LM_SCORE_TOP_EDGES) {
                    let mut text = prev.text.clone();
                    text.push_str(&edge.term);
                    let mut terms = prev.terms.clone();
                    terms.push(edge.term.clone());
                    let mut term_pinyin = prev.term_pinyin.clone();
                    term_pinyin.push(edge.pinyin.clone());
                    let lex_sum = prev.lex_sum + edge_lex_score(edge, *span_abbr);
                    let lm_score = if let Some(scorer) = language_scorer.as_mut() {
                        let cached = if let Some(&v) = lm_cache.get(&text) {
                            v
                        } else {
                            let v = scorer(context, &text).0 * LM_WEIGHT;
                            lm_cache.insert(text.clone(), v);
                            v
                        };
                        cached
                    } else {
                        0.0
                    };
                    let total_score = lex_sum + lm_score;
                    let abbreviated_word = *span_abbr > 0 && edge.span_len >= 2;
                    let lone_initial = *span_abbr > 0 && edge.span_len == 1;
                    beams[*end].push(BeamState {
                        text,
                        terms,
                        term_pinyin,
                        lex_sum,
                        score: total_score,
                        abbr_tokens: prev.abbr_tokens + *span_abbr,
                        abbreviated_words: prev.abbreviated_words + usize::from(abbreviated_word),
                        lone_initials: prev.lone_initials + usize::from(lone_initial),
                    });
                }
            }
        }
        for beam in beams.iter_mut().skip(start + 1) {
            if beam.len() > BEAM_WIDTH * 2 {
                prune_beam(beam);
            }
        }
    }

    prune_beam(&mut beams[t_len]);
    beam_out.extend(beams.pop().unwrap_or_default());
    Ok(())
}

fn prune_beam(beam: &mut Vec<BeamState>) {
    beam.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.text.cmp(&b.text)));
    let mut seen = HashSet::with_capacity(BEAM_WIDTH * 2);
    beam.retain(|state| seen.insert(state.text.clone()));
    beam.truncate(BEAM_WIDTH);
}

/// Decodes mixed Quanpin/Jianpin and multi-word Jianpin inputs against `lexicon` + optional
/// `abbreviation_lexicon`, ranked with `language_scorer` in `context`.
pub(crate) fn resolve(
    lexicon: &Lexicon,
    abbreviation_lexicon: Option<&Lexicon>,
    raw: &str,
    context: &str,
    mut language_scorer: Option<&mut dyn FnMut(&str, &str) -> (f64, bool)>,
    top_k: usize,
) -> io::Result<Option<MixedResolution>> {
    if !(MIN_INPUT_BYTES..=MAX_INPUT_BYTES).contains(&raw.len())
        || !raw.bytes().all(|byte| byte.is_ascii_lowercase())
    {
        return Ok(None);
    }
    let paths = tokenize_mixed(lexicon, raw);
    if paths.is_empty() {
        return Ok(None);
    }

    let mut single_cache = HashMap::new();
    let mut lm_cache = HashMap::new();
    let mut all_states = Vec::new();
    let mut raw_prefixes = Vec::new();

    for path in &paths {
        decode_token_path(
            lexicon,
            abbreviation_lexicon,
            raw,
            &path.tokens,
            context,
            &mut language_scorer,
            &mut single_cache,
            &mut lm_cache,
            &mut all_states,
            &mut raw_prefixes,
        )?;
    }

    // Only readings whose initials stand for words are offered; when none is, the caller keeps
    // its own partial rows rather than a page of guessed sentences (docs/155 review).
    all_states.retain(BeamState::is_word_evidenced);
    if all_states.is_empty() {
        return Ok(None);
    }

    all_states.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.terms.len().cmp(&b.terms.len()))
            .then_with(|| a.text.cmp(&b.text))
    });

    let top_abbr_tokens = all_states[0].abbr_tokens;
    let top_score = all_states[0].score;
    let mut seen_complete = HashSet::new();
    let mut candidates = Vec::new();
    for (index, state) in all_states.into_iter().enumerate() {
        // Alternatives must read every initial as part of a word and stay close to the first:
        // 今天晚上没 or 我们嗯 beside 今天为什么 and 我们 only crowd the first page.
        if index > 0
            && (state.lone_initials > 0 || state.score < top_score - ALTERNATIVE_SCORE_MARGIN)
        {
            continue;
        }
        let full_pinyin = state.term_pinyin.join(" ");
        if !seen_complete.insert((state.text.clone(), full_pinyin.clone())) {
            continue;
        }
        let n_syl = full_pinyin.split_ascii_whitespace().count();
        candidates.push(Candidate {
            stable_id: stable_candidate_id(&state.text, &full_pinyin),
            term: state.text,
            pinyin: full_pinyin,
            weight: state.score as f32,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: DecodedLexicalCoverage {
                covered_syllables: n_syl,
                total_syllables: n_syl,
            },
            terms: state.terms,
            term_pinyin: state.term_pinyin,
        });
        if candidates.len() >= top_k.max(1) {
            break;
        }
    }

    raw_prefixes.sort_by(|(a, a_cons), (b, b_cons)| {
        b_cons
            .cmp(a_cons)
            .then_with(|| b.weight.total_cmp(&a.weight))
            .then_with(|| a.term.cmp(&b.term))
    });
    let mut seen_prefix = HashSet::new();
    let mut prefix_candidates = Vec::new();
    for (cand, consumed) in raw_prefixes {
        if seen_prefix.insert((cand.term.clone(), consumed)) {
            prefix_candidates.push((cand, consumed));
            if prefix_candidates.len() >= MAX_PREFIX_CANDIDATES {
                break;
            }
        }
    }

    Ok(Some(MixedResolution {
        resolution: CandidateResolution {
            consumed_input_bytes: raw.len(),
            candidates,
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        },
        abbr_tokens: top_abbr_tokens,
        prefix_candidates,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_lexicon::{SourceEntry, encode};

    fn fixture() -> (Lexicon, Lexicon) {
        let entries = [
            ("我们", "wo men", 2000.0),
            ("我", "wo", 500.0),
            ("们", "men", 300.0),
            ("中国", "zhong guo", 2000.0),
            ("中国人", "zhong guo ren", 1800.0),
            ("中", "zhong", 600.0),
            ("国", "guo", 400.0),
            ("人", "ren", 900.0),
            ("手机", "shou ji", 1500.0),
            ("收", "shou", 400.0),
            ("手", "shou", 300.0),
            ("就", "jiu", 1200.0),
            ("知道", "zhi dao", 1800.0),
            ("终于", "zhong yu", 1200.0),
            ("长", "zhang", 900.0),
            ("你好", "ni hao", 1900.0),
            ("世界", "shi jie", 1700.0),
            ("你", "ni", 600.0),
            ("好", "hao", 600.0),
            ("肉体上", "rou ti shang", 1500.0),
        ]
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let mut abbr_entries = lex.abbreviation_entries(4, 16, 0.0).unwrap();
        abbr_entries.push(SourceEntry {
            term: "你".into(),
            pinyin: "ni".into(),
            weight: 100.0,
        });
        let abbr = Lexicon::from_bytes(encode(&abbr_entries).unwrap()).unwrap();
        (lex, abbr)
    }

    #[test]
    fn resolves_mixed_quanpin_jianpin_and_multiword_jianpin_phrases() {
        let (lex, abbr) = fixture();
        for (raw, expected) in [
            ("wmen", "我们"),
            ("zgren", "中国人"),
            ("shoujjzd", "手机就知道"),
            ("zhongyz", "终于长"),
            ("nihaosj", "你好世界"),
            ("nhsj", "你好世界"),
        ] {
            let res = resolve(&lex, Some(&abbr), raw, "", None, 8)
                .unwrap()
                .unwrap_or_else(|| panic!("expected mixed resolution for {raw}"));
            assert_eq!(res.resolution.consumed_input_bytes, raw.len());
            assert_eq!(res.resolution.candidates[0].term, expected, "raw={raw}");
        }
    }

    #[test]
    fn resolves_single_full_single_initial_even_without_abbreviation_lexicon() {
        let (lex, _abbr) = fixture();
        let res = resolve(&lex, None, "wmen", "", None, 8).unwrap().unwrap();
        assert_eq!(res.resolution.candidates[0].term, "我们");
        let shouj = resolve(&lex, None, "shouj", "", None, 8).unwrap().unwrap();
        assert_eq!(shouj.resolution.candidates[0].term, "手机");
    }

    #[test]
    fn real_weight_scale_prefers_abbreviated_words_and_drops_lone_initial_chains() {
        // As in system.lexicon, single characters carry their in-word frequency: far above words.
        let entries = [
            ("今天", "jin tian", 501_272.0),
            ("为什么", "wei shen me", 500_907.0),
            ("生命", "sheng ming", 300_000.0),
            ("今", "jin", 3_000_000.0),
            ("天", "tian", 6_797_499.0),
            ("我", "wo", 29_569_260.0),
            ("是", "shi", 31_422_712.0),
            ("没", "mei", 7_560_391.0),
            ("吗", "ma", 9_028_487.0),
            ("如", "ru", 4_308_194.0),
            ("他", "ta", 17_596_472.0),
        ]
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let mut abbr_entries = lex.abbreviation_entries(4, 16, 0.0).unwrap();
        // The format needs one complete syllable in its table (as in `fixture`).
        abbr_entries.push(SourceEntry {
            term: "我".into(),
            pinyin: "wo".into(),
            weight: 100.0,
        });
        let abbr = Lexicon::from_bytes(encode(&abbr_entries).unwrap()).unwrap();
        let res = resolve(&lex, Some(&abbr), "jintianwsm", "", None, 8)
            .unwrap()
            .expect("an abbreviated word backs the reading");
        assert_eq!(res.resolution.candidates[0].term, "今天为什么");
        assert!(
            res.resolution
                .candidates
                .iter()
                .all(|candidate| candidate.term != "今天我是没"),
            "{:?}",
            res.resolution.candidates
        );
        // An English word splits into initials that stand for lone characters only.
        assert!(resolve(&lex, Some(&abbr), "rust", "", None, 8).unwrap().is_none());
    }

    #[test]
    fn prefix_candidates_track_exact_typed_bytes() {
        let (lex, abbr) = fixture();
        let res = resolve(&lex, Some(&abbr), "shoujjzd", "", None, 8)
            .unwrap()
            .unwrap();
        assert!(
            res.prefix_candidates
                .iter()
                .any(|(cand, consumed)| cand.term == "手机" && *consumed == "shouj".len()),
            "{:?}",
            res.prefix_candidates
        );
    }
}
