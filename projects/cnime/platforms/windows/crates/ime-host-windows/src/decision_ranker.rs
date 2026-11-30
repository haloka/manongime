//! Learned correction of the decision layer's first choice (docs/111).
//!
//! The rules and margins of `language_decision.rs` choose a first; this model then scores every
//! judged candidate and replaces that first by its best eligible candidate only when the candidate
//! leads it by the model's margin (its word-list margin for homophone word lists). It was trained
//! on traced decisions of general-corpus sentences that none of the language models saw (their
//! validation bucket), with the typed sentence as the label, so it learns how far each evidence
//! source can be trusted in which situation instead of one fixed weight per source. Each candidate
//! is described on its own, relative to the decoder first (`scored[0]`), relative to the request's
//! best value, and by the request itself; a model may also read the conditional
//! pinyin-to-character scores (docs/112), the lattice scores (B2) and the right-to-left
//! pinyin-to-character scores. The section holds one model per decision mode (a logistic scorer or
//! regression trees), each with the feature blocks it reads.
//! `python/cnime_train/decision_ranker.py` is the reference for the features and the section.
use std::io;

/// Features of every model.
pub(crate) const FEATURES: usize = 49;
/// Features appended for a model that reads the pinyin-to-character scores.
pub(crate) const P2C_FEATURES: usize = 7;
/// Features appended after those for a model that also reads the lattice scores (B2, docs/112).
pub(crate) const LATTICE_FEATURES: usize = 4;
/// Features appended last for a model that reads the right-to-left pinyin-to-character scores
/// (docs/113).
pub(crate) const R2L_FEATURES: usize = 4;
/// Feature blocks after `FEATURES`, in column order.
pub(crate) const BLOCK_P2C: u32 = 1;
pub(crate) const BLOCK_LATTICE: u32 = 2;
pub(crate) const BLOCK_R2L: u32 = 4;
/// Version 2 stores each model's feature count (`FEATURES`, + P2C, + P2C + lattice); version 3 stores
/// its feature blocks.
const SECTION_VERSIONS: [u32; 2] = [2, 3];
const LEAF: u16 = 0xFFFF;
const MAX_TREES: u32 = 4096;
const MAX_NODES: u32 = 4096;
const MAX_MARGIN: f64 = 64.0;
const MAX_VALUE: f64 = 1.0e6;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// The decision mode a model was trained for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Mode {
    /// The n-gram decision (enhanced model off).
    Base,
    /// The decision with the neural model.
    Enhanced,
}

impl Mode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Enhanced => "enhanced",
        }
    }
}

/// One judged candidate with the values the decision layer gave it.
pub(crate) struct Item {
    pub lexical: f64,
    pub language: f64,
    pub association: f64,
    pub neural: f64,
    pub pronoun: f64,
    /// The decision scale of the mode's parameters (`Scored::combined`).
    pub current: f64,
    pub covered: usize,
    pub terms: usize,
    pub unknown: bool,
    /// Position of the source in primary, recall, guided, substitution, pronoun.
    pub source: usize,
    pub primary_rank: Option<usize>,
    /// Pinyin-to-character log probability and floored characters (`None` when not scored).
    pub p2c: Option<(f64, usize)>,
    /// Lattice score (`None` outside the decoder first's segmentation or without a lattice).
    pub lattice: Option<f64>,
    /// Right-to-left pinyin-to-character log probability (`None` when not scored).
    pub p2c_r2l: Option<f64>,
}

/// Facts of the request shared by its candidates.
pub(crate) struct Facts {
    /// The editor context ends with a Han character.
    pub has_context: bool,
    pub context_characters: usize,
    pub exact: bool,
    pub raw_characters: usize,
    pub neural_applied: bool,
}

struct Node {
    feature: u16,
    left: u32,
    right: u32,
    threshold: f64,
    value: f64,
}

enum Kind {
    Logit {
        bias: f64,
        weights: Vec<f64>,
    },
    /// A split sends `x <= threshold` left; a request's score is the sum of its leaf values.
    Trees(Vec<Vec<Node>>),
}

pub(crate) struct Model {
    /// The feature blocks after `FEATURES` (`BLOCK_*`).
    blocks: u32,
    margin: f64,
    /// The margin of homophone word lists (single dictionary-entry inputs).
    word_margin: f64,
    kind: Kind,
}

/// The model's decision for one request.
pub(crate) struct Choice {
    /// Model score of every candidate.
    pub scores: Vec<f64>,
    /// The first after the correction (the rules' first when no candidate leads it by the margin).
    pub first: usize,
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl Cursor<'_> {
    fn take<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let end = self
            .offset
            .checked_add(N)
            .ok_or_else(|| invalid("ranker offset overflow"))?;
        let value = self
            .bytes
            .get(self.offset..end)
            .ok_or_else(|| invalid("truncated decision ranker"))?;
        self.offset = end;
        Ok(value.try_into().unwrap())
    }
    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.take()?))
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take()?))
    }
    fn f64(&mut self) -> io::Result<f64> {
        let value = f64::from_le_bytes(self.take()?);
        if !value.is_finite() || value.abs() > MAX_VALUE {
            return Err(invalid("invalid decision ranker value"));
        }
        Ok(value)
    }
}

/// The optional ranker section of the primary language model (`character_language.rs`).
pub(crate) struct DecisionRanker {
    base: Option<Model>,
    enhanced: Option<Model>,
}

impl DecisionRanker {
    /// Read the section at `offset`; returns it and the offset after it.
    pub(crate) fn read(bytes: &[u8], offset: usize) -> io::Result<(Self, usize)> {
        let mut cursor = Cursor { bytes, offset };
        let version = cursor.u32()?;
        let count = cursor.u32()?;
        if !SECTION_VERSIONS.contains(&version) || !(1..=2).contains(&count) {
            return Err(invalid("invalid decision ranker header"));
        }
        let mut ranker = Self {
            base: None,
            enhanced: None,
        };
        for _ in 0..count {
            let mode = cursor.u32()?;
            let kind = cursor.u32()?;
            let layout = cursor.u32()?;
            let blocks = if version == 2 {
                match layout as usize {
                    FEATURES => 0,
                    width if width == FEATURES + P2C_FEATURES => BLOCK_P2C,
                    width if width == FEATURES + P2C_FEATURES + LATTICE_FEATURES => {
                        BLOCK_P2C | BLOCK_LATTICE
                    }
                    _ => return Err(invalid("invalid decision ranker feature count")),
                }
            } else if layout & !(BLOCK_P2C | BLOCK_LATTICE | BLOCK_R2L) == 0 {
                layout
            } else {
                return Err(invalid("invalid decision ranker feature blocks"));
            };
            let features = width(blocks);
            let margin = cursor.f64()?;
            let word_margin = cursor.f64()?;
            if !(0.0..=MAX_MARGIN).contains(&margin) || !(0.0..=MAX_MARGIN).contains(&word_margin) {
                return Err(invalid("invalid decision ranker margin"));
            }
            let kind = match kind {
                0 => {
                    let bias = cursor.f64()?;
                    let weights = (0..features)
                        .map(|_| cursor.f64())
                        .collect::<io::Result<Vec<_>>>()?;
                    Kind::Logit { bias, weights }
                }
                1 => {
                    let trees = cursor.u32()?;
                    if trees == 0 || trees > MAX_TREES {
                        return Err(invalid("invalid decision ranker tree count"));
                    }
                    let mut forest = Vec::with_capacity(trees as usize);
                    for _ in 0..trees {
                        forest.push(read_tree(&mut cursor, features)?);
                    }
                    Kind::Trees(forest)
                }
                _ => return Err(invalid("unknown decision ranker kind")),
            };
            let slot = match mode {
                0 => &mut ranker.base,
                1 => &mut ranker.enhanced,
                _ => return Err(invalid("unknown decision ranker mode")),
            };
            let model = Model {
                blocks,
                margin,
                word_margin,
                kind,
            };
            if slot.replace(model).is_some() {
                return Err(invalid("duplicate decision ranker mode"));
            }
        }
        Ok((ranker, cursor.offset))
    }

    pub(crate) fn model(&self, mode: Mode) -> Option<&Model> {
        match mode {
            Mode::Base => self.base.as_ref(),
            Mode::Enhanced => self.enhanced.as_ref(),
        }
    }
}

/// Nodes are stored in preorder; children always follow their parent, so evaluation ends.
fn read_tree(cursor: &mut Cursor<'_>, features: usize) -> io::Result<Vec<Node>> {
    let count = cursor.u32()?;
    if count == 0 || count > MAX_NODES {
        return Err(invalid("invalid decision ranker tree size"));
    }
    let mut nodes = Vec::with_capacity(count as usize);
    for index in 0..count {
        let feature = cursor.u16()?;
        let reserved = cursor.u16()?;
        let left = cursor.u32()?;
        let right = cursor.u32()?;
        let threshold = cursor.f64()?;
        let value = cursor.f64()?;
        let split_ok = usize::from(feature) < features
            && (index + 1..count).contains(&left)
            && (index + 1..count).contains(&right);
        if reserved != 0 || (feature != LEAF && !split_ok) {
            return Err(invalid("invalid decision ranker node"));
        }
        nodes.push(Node {
            feature,
            left,
            right,
            threshold,
            value,
        });
    }
    Ok(nodes)
}

impl Model {
    fn score(&self, row: &[f64]) -> f64 {
        match &self.kind {
            Kind::Logit { bias, weights } => weights
                .iter()
                .zip(row)
                .fold(*bias, |total, (weight, value)| total + weight * value),
            Kind::Trees(trees) => trees
                .iter()
                .map(|tree| {
                    let mut node = &tree[0];
                    while node.feature != LEAF {
                        node = if row[usize::from(node.feature)] <= node.threshold {
                            &tree[node.left as usize]
                        } else {
                            &tree[node.right as usize]
                        };
                    }
                    node.value
                })
                .sum(),
        }
    }

    /// Whether the model reads the pinyin-to-character features.
    pub(crate) fn reads_p2c(&self) -> bool {
        self.blocks & BLOCK_P2C != 0
    }

    /// Score every candidate and keep the rules' first `rule_first` unless the best candidate
    /// `eligible` allows leads it by the margin (the word-list margin for an exact input).
    pub(crate) fn choose(
        &self,
        items: &[Item],
        facts: &Facts,
        rule_first: usize,
        eligible: impl Fn(usize) -> bool,
    ) -> Choice {
        let scores = rows(items, facts, rule_first, self.blocks)
            .iter()
            .map(|row| self.score(row))
            .collect::<Vec<_>>();
        let mut best: Option<usize> = None;
        for (index, score) in scores.iter().enumerate() {
            if eligible(index) && best.is_none_or(|best| *score > scores[best]) {
                best = Some(index);
            }
        }
        let margin = if facts.exact {
            self.word_margin
        } else {
            self.margin
        };
        let first = best
            .filter(|best| *best != rule_first && scores[*best] - scores[rule_first] >= margin)
            .unwrap_or(rule_first);
        Choice { scores, first }
    }
}

/// Row width of a model reading `blocks`.
fn width(blocks: u32) -> usize {
    let block = |bit: u32, width: usize| if blocks & bit != 0 { width } else { 0 };
    FEATURES
        + block(BLOCK_P2C, P2C_FEATURES)
        + block(BLOCK_LATTICE, LATTICE_FEATURES)
        + block(BLOCK_R2L, R2L_FEATURES)
}

/// Rank of each value in descending order (ties keep candidate order).
fn ranks(values: &[f64]) -> Vec<f64> {
    let mut order = (0..values.len()).collect::<Vec<_>>();
    order.sort_by(|left, right| {
        values[*right]
            .partial_cmp(&values[*left])
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.cmp(right))
    });
    let mut rank = vec![0.0; values.len()];
    for (position, index) in order.into_iter().enumerate() {
        rank[index] = position as f64;
    }
    rank
}

fn flag(value: bool) -> f64 {
    if value { 1.0 } else { 0.0 }
}

/// The P2C columns (`decision_ranker.py` `P2C_FEATURES`): the score (unscored candidates get the
/// request's lowest score minus 5, or 0), its difference to the decoder first and to the best, its
/// rank, the floored characters, whether it is unscored, and the score after a Han context.
fn p2c_columns(items: &[Item], has_context: f64) -> [Vec<f64>; P2C_FEATURES] {
    let lowest = items
        .iter()
        .filter_map(|item| item.p2c.map(|(value, _)| value))
        .fold(f64::INFINITY, f64::min);
    let fill = if lowest.is_finite() {
        lowest - 5.0
    } else {
        0.0
    };
    let value = items
        .iter()
        .map(|item| item.p2c.map_or(fill, |(value, _)| value))
        .collect::<Vec<_>>();
    let best = value.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    [
        value.clone(),
        value.iter().map(|v| v - value[0]).collect(),
        value.iter().map(|v| v - best).collect(),
        ranks(&value),
        items
            .iter()
            .map(|item| item.p2c.map_or(0.0, |(_, floored)| floored as f64))
            .collect(),
        items.iter().map(|item| flag(item.p2c.is_none())).collect(),
        value.iter().map(|v| has_context * v).collect(),
    ]
}

/// Four columns of an optional score (`decision_ranker.py` `score_columns`): the score (unscored
/// candidates get the request's lowest score minus 5, or 0), its difference to the decoder first
/// and to the best, and its rank. The lattice (`LATTICE_FEATURES`) and right-to-left
/// (`R2L_FEATURES`) blocks have this shape.
fn score_columns(values: impl Iterator<Item = Option<f64>> + Clone) -> [Vec<f64>; 4] {
    let lowest = values.clone().flatten().fold(f64::INFINITY, f64::min);
    let fill = if lowest.is_finite() {
        lowest - 5.0
    } else {
        0.0
    };
    let value = values
        .map(|value| value.unwrap_or(fill))
        .collect::<Vec<_>>();
    let best = value.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    [
        value.clone(),
        value.iter().map(|v| v - value[0]).collect(),
        value.iter().map(|v| v - best).collect(),
        ranks(&value),
    ]
}

/// Feature rows in the order of `decision_ranker.py` `FEATURES`, then the `blocks` the model reads
/// (`P2C_FEATURES`, `LATTICE_FEATURES`, `R2L_FEATURES`).
#[allow(clippy::cast_precision_loss)]
fn rows(items: &[Item], facts: &Facts, rule_first: usize, blocks: u32) -> Vec<Vec<f64>> {
    let column = |value: fn(&Item) -> f64| items.iter().map(value).collect::<Vec<_>>();
    let main = [
        column(|item| item.lexical),
        column(|item| item.language),
        column(|item| item.association),
        column(|item| item.neural),
        column(|item| item.pronoun),
        column(|item| item.current),
    ];
    let maximum = |values: &[f64]| values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    // lexical, language, neural and current are also compared with the request's best value.
    let compared = [0, 1, 3, 5];
    let best = compared.map(|column| maximum(&main[column]));
    let rank = compared.map(|column| ranks(&main[column]));
    let widest = items.iter().map(|item| item.covered).max().unwrap_or(0) as f64;
    let floor = main[3].iter().copied().fold(f64::INFINITY, f64::min);
    let has_context = flag(facts.has_context);
    let exact = flag(facts.exact);
    let promoted = flag(rule_first != 0);
    let p2c = (blocks & BLOCK_P2C != 0).then(|| p2c_columns(items, has_context));
    let lattice =
        (blocks & BLOCK_LATTICE != 0).then(|| score_columns(items.iter().map(|item| item.lattice)));
    let r2l =
        (blocks & BLOCK_R2L != 0).then(|| score_columns(items.iter().map(|item| item.p2c_r2l)));
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let mut row = Vec::with_capacity(width(blocks));
            let mut push = |value: f64| row.push(value);
            for values in &main {
                push(values[index]);
            }
            for values in &main {
                push(values[index] - values[0]);
            }
            for (column, best) in compared.iter().zip(best) {
                push(main[*column][index] - best);
            }
            for rank in &rank {
                push(rank[index]);
            }
            push(item.covered as f64);
            push(item.covered as f64 / widest.max(1.0));
            push(item.terms as f64);
            push(flag(item.unknown));
            push(flag(facts.neural_applied && item.neural == floor));
            for source in 0..5 {
                push(flag(item.source == source));
            }
            let primary_rank = item.primary_rank;
            push(flag(primary_rank == Some(0)));
            push(flag(primary_rank == Some(1)));
            push(flag(primary_rank == Some(2)));
            push(flag(
                primary_rank.is_some_and(|rank| (3..=5).contains(&rank)),
            ));
            push(flag(primary_rank.is_some_and(|rank| rank >= 6)));
            push(flag(primary_rank.is_none()));
            push(has_context);
            push(facts.context_characters.min(64) as f64);
            push(exact);
            push(facts.raw_characters as f64);
            push(items.len() as f64);
            push(flag(facts.neural_applied));
            push(has_context * item.language);
            push(has_context * item.neural);
            push(has_context * item.association);
            push(exact * item.language);
            push(exact * item.lexical);
            push(flag(index == rule_first));
            push(promoted);
            debug_assert_eq!(row.len(), FEATURES);
            if let Some(columns) = &p2c {
                row.extend(columns.iter().map(|column| column[index]));
            }
            if let Some(columns) = &lattice {
                row.extend(columns.iter().map(|column| column[index]));
            }
            if let Some(columns) = &r2l {
                row.extend(columns.iter().map(|column| column[index]));
            }
            row
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A version-2 section with one model per entry: (mode, (margin, word-list margin), bias, logit
    /// weights; the weights give the feature count) or (mode, margins, feature count, trees of nodes
    /// (feature, left, right, threshold, value)).
    pub(crate) enum Spec {
        Logit(u32, (f64, f64), f64, Vec<f64>),
        Trees(u32, (f64, f64), usize, Vec<Vec<(u16, u32, u32, f64, f64)>>),
    }

    pub(crate) fn section(models: &[Spec]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for value in [2, models.len() as u32] {
            bytes.extend(value.to_le_bytes());
        }
        for model in models {
            match model {
                Spec::Logit(mode, (margin, word_margin), bias, weights) => {
                    bytes.extend(mode.to_le_bytes());
                    bytes.extend(0_u32.to_le_bytes());
                    bytes.extend((weights.len() as u32).to_le_bytes());
                    bytes.extend(margin.to_le_bytes());
                    bytes.extend(word_margin.to_le_bytes());
                    bytes.extend(bias.to_le_bytes());
                    for weight in weights {
                        bytes.extend(weight.to_le_bytes());
                    }
                }
                Spec::Trees(mode, (margin, word_margin), features, trees) => {
                    bytes.extend(mode.to_le_bytes());
                    bytes.extend(1_u32.to_le_bytes());
                    bytes.extend((*features as u32).to_le_bytes());
                    bytes.extend(margin.to_le_bytes());
                    bytes.extend(word_margin.to_le_bytes());
                    bytes.extend((trees.len() as u32).to_le_bytes());
                    for tree in trees {
                        bytes.extend((tree.len() as u32).to_le_bytes());
                        for (feature, left, right, threshold, value) in tree {
                            bytes.extend(feature.to_le_bytes());
                            bytes.extend(0_u16.to_le_bytes());
                            bytes.extend(left.to_le_bytes());
                            bytes.extend(right.to_le_bytes());
                            bytes.extend(threshold.to_le_bytes());
                            bytes.extend(value.to_le_bytes());
                        }
                    }
                }
            }
        }
        bytes
    }

    fn item(lexical: f64, language: f64, source: usize, primary_rank: Option<usize>) -> Item {
        Item {
            lexical,
            language,
            association: 0.0,
            neural: 0.0,
            pronoun: 0.0,
            current: lexical + language,
            covered: 2,
            terms: 2,
            unknown: false,
            source,
            primary_rank,
            p2c: None,
            lattice: None,
            p2c_r2l: None,
        }
    }

    fn facts() -> Facts {
        Facts {
            has_context: true,
            context_characters: 80,
            exact: false,
            raw_characters: 12,
            neural_applied: false,
        }
    }

    #[test]
    fn rows_describe_candidates_relative_to_the_first_and_the_best() {
        let items = [
            item(-10.0, -20.0, 0, Some(0)),
            item(-12.0, -15.0, 1, None),
            item(-11.0, -25.0, 0, Some(7)),
        ];
        let rows = rows(&items, &facts(), 1, 0);
        let second = &rows[1];
        assert_eq!(second[0..2], [-12.0, -15.0]);
        assert_eq!(second[5], -27.0);
        assert_eq!(second[6..8], [-2.0, 5.0]);
        assert_eq!(second[11], -27.0 - -30.0);
        // m_lexical, m_language, m_neural, m_current and their ranks.
        assert_eq!(second[12..16], [-2.0, 0.0, 0.0, 0.0]);
        assert_eq!(second[16..20], [2.0, 0.0, 1.0, 0.0]);
        assert_eq!(second[25..30], [0.0, 1.0, 0.0, 0.0, 0.0]);
        assert_eq!(second[30..36], [0.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
        assert_eq!(rows[2][34], 1.0);
        assert_eq!(second[36..42], [1.0, 64.0, 0.0, 12.0, 3.0, 0.0]);
        assert_eq!(second[42], -15.0);
        assert_eq!([second[47], second[48], rows[0][47]], [1.0, 1.0, 0.0]);
    }

    #[test]
    fn a_candidate_replaces_the_rules_first_only_by_the_margin_and_when_eligible() {
        // One tree: language (feature 1) above -18 scores 3, otherwise 0; word lists need 4.
        let bytes = section(&[Spec::Trees(
            1,
            (2.0, 4.0),
            FEATURES,
            vec![vec![
                (1, 1, 2, -18.0, 0.0),
                (LEAF, 0, 0, 0.0, 0.0),
                (LEAF, 0, 0, 0.0, 3.0),
            ]],
        )]);
        let (ranker, end) = DecisionRanker::read(&bytes, 0).unwrap();
        assert_eq!(end, bytes.len());
        assert!(ranker.model(Mode::Base).is_none());
        let model = ranker.model(Mode::Enhanced).unwrap();
        let items = [item(-10.0, -20.0, 0, Some(0)), item(-12.0, -15.0, 1, None)];
        let choice = model.choose(&items, &facts(), 0, |_| true);
        assert_eq!(
            (choice.scores.as_slice(), choice.first),
            ([0.0, 3.0].as_slice(), 1)
        );
        assert_eq!(
            model.choose(&items, &facts(), 0, |index| index == 0).first,
            0
        );
        let word_list = Facts {
            exact: true,
            ..facts()
        };
        assert_eq!(model.choose(&items, &word_list, 0, |_| true).first, 0);
        let bytes = section(&[Spec::Logit(0, (2.0, 0.25), 0.5, {
            let mut weights = vec![0.0; FEATURES];
            weights[1] = 0.1;
            weights
        })]);
        let (ranker, _) = DecisionRanker::read(&bytes, 0).unwrap();
        // 0.5 lead: below the margin, the rules' first stays.
        let choice = ranker
            .model(Mode::Base)
            .unwrap()
            .choose(&items, &facts(), 0, |_| true);
        assert_eq!(choice.first, 0);
        assert!((choice.scores[1] - choice.scores[0] - 0.5).abs() < 1e-12);
        let model = ranker.model(Mode::Base).unwrap();
        assert_eq!(model.choose(&items, &word_list, 0, |_| true).first, 1);
    }

    #[test]
    fn lattice_columns_follow_the_p2c_columns_in_the_widest_layout() {
        let mut items = [
            item(-10.0, -20.0, 0, Some(0)),
            item(-12.0, -15.0, 5, None),
            item(-11.0, -25.0, 0, Some(7)),
        ];
        items[0].lattice = Some(-4.0);
        items[1].lattice = Some(-2.5);
        let width = FEATURES + P2C_FEATURES + LATTICE_FEATURES;
        let table = rows(&items, &facts(), 0, BLOCK_P2C | BLOCK_LATTICE);
        assert!(table.iter().all(|row| row.len() == width));
        let lattice = |index: usize| table[index][FEATURES + P2C_FEATURES..].to_vec();
        // value, - first, - best, rank; the unscored third gets the lowest score minus 5.
        assert_eq!(lattice(0), [-4.0, 0.0, -1.5, 1.0]);
        assert_eq!(lattice(1), [-2.5, 1.5, 0.0, 0.0]);
        assert_eq!(lattice(2), [-9.0, -5.0, -6.5, 2.0]);
        // A lattice sentence (source 5) has no source indicator of its own.
        assert_eq!(table[1][25..30], [0.0; 5]);
        let section = section(&[Spec::Logit(1, (1.0, 1.0), 0.0, vec![0.0; width])]);
        assert!(DecisionRanker::read(&section, 0).is_ok());
    }

    #[test]
    fn a_version_3_section_names_its_blocks_and_right_to_left_columns_come_last() {
        let mut items = [
            item(-10.0, -20.0, 0, Some(0)),
            item(-12.0, -15.0, 1, None),
            item(-11.0, -25.0, 0, Some(7)),
        ];
        items[0].p2c = Some((-3.0, 0));
        items[1].p2c = Some((-1.0, 0));
        items[0].p2c_r2l = Some(-2.0);
        items[1].p2c_r2l = Some(-6.0);
        let blocks = BLOCK_P2C | BLOCK_R2L;
        let width = FEATURES + P2C_FEATURES + R2L_FEATURES;
        let mut weights = vec![0.0; width];
        // The right-to-left score alone: it prefers the decoder first over the second.
        weights[FEATURES + P2C_FEATURES] = 1.0;
        let mut bytes = Vec::new();
        for value in [3_u32, 1, 0, 0, blocks] {
            bytes.extend(value.to_le_bytes());
        }
        for value in [0.5_f64, 0.5, 0.0].into_iter().chain(weights) {
            bytes.extend(value.to_le_bytes());
        }
        let (ranker, end) = DecisionRanker::read(&bytes, 0).unwrap();
        assert_eq!(end, bytes.len());
        let model = ranker.model(Mode::Base).unwrap();
        assert!(model.reads_p2c());
        let table = rows(&items, &facts(), 0, blocks);
        assert!(table.iter().all(|row| row.len() == width));
        let r2l = |index: usize| table[index][FEATURES + P2C_FEATURES..].to_vec();
        assert_eq!(r2l(0), [-2.0, 0.0, 0.0, 0.0]);
        assert_eq!(r2l(1), [-6.0, -4.0, -4.0, 1.0]);
        assert_eq!(r2l(2), [-11.0, -9.0, -9.0, 2.0]);
        assert_eq!(model.choose(&items, &facts(), 1, |_| true).first, 0);
        // Unknown blocks are refused.
        let mut unknown = bytes.clone();
        unknown[16..20].copy_from_slice(&8_u32.to_le_bytes());
        assert!(DecisionRanker::read(&unknown, 0).is_err());
    }

    #[test]
    fn p2c_columns_fill_unscored_candidates_below_the_lowest_score() {
        let mut items = [
            item(-10.0, -20.0, 0, Some(0)),
            item(-12.0, -15.0, 1, None),
            item(-11.0, -25.0, 0, Some(7)),
        ];
        items[0].p2c = Some((-3.0, 0));
        items[2].p2c = Some((-1.0, 1));
        let table = rows(&items, &facts(), 0, BLOCK_P2C);
        assert!(table.iter().all(|row| row.len() == FEATURES + P2C_FEATURES));
        let p2c = |index: usize| table[index][FEATURES..].to_vec();
        // value, - first, - best, rank, floored, unscored, after a Han context.
        assert_eq!(p2c(0), [-3.0, 0.0, -2.0, 1.0, 0.0, 0.0, -3.0]);
        assert_eq!(p2c(1), [-8.0, -5.0, -7.0, 2.0, 0.0, 1.0, -8.0]);
        assert_eq!(p2c(2), [-1.0, 2.0, 0.0, 0.0, 1.0, 0.0, -1.0]);
        for item in &mut items {
            item.p2c = None;
        }
        let table = rows(&items, &facts(), 0, BLOCK_P2C);
        assert_eq!(table[1][FEATURES..], [0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0]);
        // A model that reads them: one tree on the P2C score.
        let bytes = section(&[Spec::Trees(
            1,
            (0.5, 0.5),
            FEATURES + P2C_FEATURES,
            vec![vec![
                (FEATURES as u16, 1, 2, -2.0, 0.0),
                (LEAF, 0, 0, 0.0, 0.0),
                (LEAF, 0, 0, 0.0, 1.0),
            ]],
        )]);
        let (ranker, _) = DecisionRanker::read(&bytes, 0).unwrap();
        items[0].p2c = Some((-3.0, 0));
        items[2].p2c = Some((-1.0, 1));
        let choice = ranker
            .model(Mode::Enhanced)
            .unwrap()
            .choose(&items, &facts(), 0, |_| true);
        assert_eq!((choice.scores, choice.first), (vec![0.0, 0.0, 1.0], 2));
        // A feature count other than the two layouts, or a split beyond it, is rejected.
        let odd = section(&[Spec::Logit(0, (1.0, 1.0), 0.0, vec![0.0; FEATURES + 1])]);
        assert!(DecisionRanker::read(&odd, 0).is_err());
        let beyond = section(&[Spec::Trees(
            0,
            (1.0, 1.0),
            FEATURES,
            vec![vec![
                (FEATURES as u16, 1, 2, 0.0, 0.0),
                (LEAF, 0, 0, 0.0, 0.0),
                (LEAF, 0, 0, 0.0, 1.0),
            ]],
        )]);
        assert!(DecisionRanker::read(&beyond, 0).is_err());
    }

    #[test]
    fn malformed_sections_fail_closed() {
        let tree = |left, right| {
            section(&[Spec::Trees(
                0,
                (1.0, 1.0),
                FEATURES,
                vec![vec![
                    (1, left, right, 0.0, 0.0),
                    (LEAF, 0, 0, 0.0, 1.0),
                    (LEAF, 0, 0, 0.0, 2.0),
                ]],
            )])
        };
        assert!(DecisionRanker::read(&tree(1, 2), 0).is_ok());
        // A child before its parent could loop.
        assert!(DecisionRanker::read(&tree(0, 2), 0).is_err());
        assert!(DecisionRanker::read(&tree(1, 3), 0).is_err());
        let mut truncated = tree(1, 2);
        truncated.pop();
        assert!(DecisionRanker::read(&truncated, 0).is_err());
        let twice = section(&[
            Spec::Logit(0, (1.0, 1.0), 0.0, vec![0.0; FEATURES]),
            Spec::Logit(0, (1.0, 1.0), 0.0, vec![0.0; FEATURES]),
        ]);
        assert!(DecisionRanker::read(&twice, 0).is_err());
        let infinite = section(&[Spec::Logit(
            0,
            (1.0, 1.0),
            f64::INFINITY,
            vec![0.0; FEATURES],
        )]);
        assert!(DecisionRanker::read(&infinite, 0).is_err());
        let negative = section(&[Spec::Logit(0, (1.0, -1.0), 0.0, vec![0.0; FEATURES])]);
        assert!(DecisionRanker::read(&negative, 0).is_err());
    }
}
