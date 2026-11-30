//! Conditional pinyin-to-character model for primary-column rescoring in one prefix-tree pass
//! (docs/112).
//!
//! The package comes from `scripts/export-p2c-model.py`: one ONNX graph with inputs `context`,
//! `syllables` (int64 [1, n]), `node_previous`, `node_syllable`, `node_offset` (int64 [nodes]),
//! `allowed` (bool [1, 1, tokens, tokens]), `edge_node`, `edge_char` (int64 [edges]) and outputs
//! `edge_log_prob` (float [edges]) and `edge_member` (bool [edges]), plus a JSON vocabulary
//! `{"characters": [...], "syllables": [...]}` whose first characters are the special tokens. The
//! context and the syllables of one segmentation see each other; the candidates' character prefixes
//! form a tree whose nodes see them, their ancestors and themselves, and each node predicts the next
//! character over its syllable's homophone set. `cnime_train.p2c` is the reference.
//!
//! An optional second graph (`scripts/export-p2c-lattice.py`, the non-autoregressive model) gives
//! every syllable position the log probabilities of its homophone set in one pass (`context`,
//! `syllables` -> `slot_log_prob`, `slot_char`, both [span, slots]); the decision layer joins the
//! best characters of every position into new candidate sentences (B2).
use std::collections::HashMap;
use std::path::Path;

use ort::session::{Session, builder::GraphOptimizationLevel};
use ort::value::{Tensor, TensorElementType};

use super::{
    MODEL_FILE_BYTES_HARD, OrtModelError, initialize_runtime, read_json, tensor_schema_matches,
    validate_regular_file,
};

const SPECIALS: [&str; 4] = ["<pad>", "<unk>", "<sep>", "<cls>"];
const PADDING: i64 = 0;
const UNKNOWN: i64 = 1;
const SEPARATOR: i64 = 2;
const BEGIN: i64 = 3;
const MAX_VOCABULARY: usize = 65_536;
const MAX_SYLLABLE_INVENTORY: usize = 4_096;
/// Editor-context tokens of the current sentence kept before the syllables (training-time rule).
pub const MAX_P2C_CONTEXT_TOKENS: usize = 64;
/// The learned span offsets.
pub const MAX_P2C_SYLLABLES: usize = 16;
pub const MAX_P2C_CANDIDATES: usize = 32;
/// Per syllable position, every character of its homophone set with its log probability (descending).
pub type PinyinToCharacterLattice = Vec<Vec<(char, f32)>>;
const SENTENCE_MARKS: [char; 9] = ['。', '！', '？', '!', '?', '；', ';', '\n', '\r'];
const INPUTS: [(&str, TensorElementType, usize); 8] = [
    ("context", TensorElementType::Int64, 2),
    ("syllables", TensorElementType::Int64, 2),
    ("node_previous", TensorElementType::Int64, 1),
    ("node_syllable", TensorElementType::Int64, 1),
    ("node_offset", TensorElementType::Int64, 1),
    ("allowed", TensorElementType::Bool, 4),
    ("edge_node", TensorElementType::Int64, 1),
    ("edge_char", TensorElementType::Int64, 1),
];
const OUTPUTS: [(&str, TensorElementType); 2] = [
    ("edge_log_prob", TensorElementType::Float32),
    ("edge_member", TensorElementType::Bool),
];
const LATTICE_INPUTS: [(&str, TensorElementType, usize); 2] = [
    ("context", TensorElementType::Int64, 2),
    ("syllables", TensorElementType::Int64, 2),
];
const LATTICE_OUTPUTS: [(&str, TensorElementType, usize); 2] = [
    ("slot_log_prob", TensorElementType::Float32, 2),
    ("slot_char", TensorElementType::Int64, 2),
];

fn han(character: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&character) || ('\u{4e00}'..='\u{9fff}').contains(&character)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Vocabulary {
    characters: Vec<String>,
    syllables: Vec<String>,
}

/// One candidate's score: the sum of its characters' log probabilities, with `floored` characters
/// outside the vocabulary or their syllable's homophone set at the model's floor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PinyinToCharacterScore {
    pub log_probability: f32,
    pub floored: usize,
}

pub struct PinyinToCharacterModel {
    session: Session,
    /// The right-to-left graph (same vocabulary and schema): it reads each candidate from its end.
    reverse: Option<Session>,
    lattice: Option<Session>,
    characters: HashMap<char, i64>,
    /// Character of every vocabulary id (specials as '\0').
    names: Vec<char>,
    syllables: HashMap<String, i64>,
}

impl std::fmt::Debug for PinyinToCharacterModel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PinyinToCharacterModel")
            .field("characters", &(self.characters.len() + SPECIALS.len()))
            .field("syllables", &self.syllables.len())
            .finish_non_exhaustive()
    }
}

impl PinyinToCharacterModel {
    pub fn load(
        runtime: &Path,
        model: &Path,
        vocabulary: &Path,
        threads: usize,
    ) -> Result<Self, OrtModelError> {
        if !(1..=2).contains(&threads) {
            return Err(OrtModelError::ThreadCount(threads));
        }
        validate_regular_file(runtime, None)?;
        validate_regular_file(model, Some(MODEL_FILE_BYTES_HARD))?;
        validate_regular_file(vocabulary, None)?;
        let vocabulary: Vocabulary = read_json(vocabulary)?;
        let (characters, syllables) = vocabulary_ids(&vocabulary)?;
        let mut names = vec!['\0'; vocabulary.characters.len()];
        for (character, id) in &characters {
            names[*id as usize] = *character;
        }
        initialize_runtime(runtime)?;
        let session = scoring_session(model, threads)?;
        Ok(Self {
            session,
            reverse: None,
            lattice: None,
            characters,
            names,
            syllables,
        })
    }

    /// Load the right-to-left scoring graph (same vocabulary) next to the left-to-right one.
    pub fn load_reverse(&mut self, model: &Path, threads: usize) -> Result<(), OrtModelError> {
        if !(1..=2).contains(&threads) {
            return Err(OrtModelError::ThreadCount(threads));
        }
        validate_regular_file(model, Some(MODEL_FILE_BYTES_HARD))?;
        self.reverse = Some(scoring_session(model, threads)?);
        Ok(())
    }

    pub fn has_reverse(&self) -> bool {
        self.reverse.is_some()
    }

    /// Load the lattice graph (same vocabulary) next to the scoring graph.
    pub fn load_lattice(&mut self, model: &Path, threads: usize) -> Result<(), OrtModelError> {
        if !(1..=2).contains(&threads) {
            return Err(OrtModelError::ThreadCount(threads));
        }
        validate_regular_file(model, Some(MODEL_FILE_BYTES_HARD))?;
        let session = session(model, threads)?;
        let inputs_valid = session.inputs().len() == LATTICE_INPUTS.len()
            && session
                .inputs()
                .iter()
                .zip(LATTICE_INPUTS)
                .all(|(input, (name, element, rank))| {
                    input.name() == name && tensor_schema_matches(input.dtype(), element, rank, &[])
                });
        let outputs_valid = session.outputs().len() == LATTICE_OUTPUTS.len()
            && session.outputs().iter().zip(LATTICE_OUTPUTS).all(
                |(output, (name, element, rank))| {
                    output.name() == name
                        && tensor_schema_matches(output.dtype(), element, rank, &[])
                },
            );
        if !inputs_valid || !outputs_valid {
            return Err(OrtModelError::InvalidSessionSchema);
        }
        self.lattice = Some(session);
        Ok(())
    }

    pub fn has_lattice(&self) -> bool {
        self.lattice.is_some()
    }

    /// Every character of each syllable position's homophone set with its log probability
    /// (descending) after the editor context; `None` without a lattice graph.
    pub fn lattice(
        &mut self,
        context: &str,
        syllables: &[&str],
    ) -> Result<Option<PinyinToCharacterLattice>, OrtModelError> {
        let Some(session) = self.lattice.as_mut() else {
            return Ok(None);
        };
        let span = syllables.len();
        if span == 0 || span > MAX_P2C_SYLLABLES {
            return Err(OrtModelError::RequestExceedsModelShape);
        }
        let syllables = syllables
            .iter()
            .map(|syllable| self.syllables.get(*syllable).copied())
            .collect::<Option<Vec<_>>>()
            .ok_or(OrtModelError::RequestExceedsModelShape)?;
        let mut context = tokenize_context(context, &self.characters);
        // The model masks padding keys itself; one stands in for an empty context.
        if context.is_empty() {
            context.push(PADDING);
        }
        let outputs = session
            .run(ort::inputs! {
                "context" => Tensor::from_array(([1, context.len()], context)).map_err(OrtModelError::runtime)?,
                "syllables" => Tensor::from_array(([1, span], syllables)).map_err(OrtModelError::runtime)?,
            })
            .map_err(OrtModelError::runtime)?;
        let (shape, values) = outputs
            .get(LATTICE_OUTPUTS[0].0)
            .ok_or(OrtModelError::MissingScoresOutput)?
            .try_extract_tensor::<f32>()
            .map_err(OrtModelError::runtime)?;
        let (char_shape, ids) = outputs
            .get(LATTICE_OUTPUTS[1].0)
            .ok_or(OrtModelError::MissingScoresOutput)?
            .try_extract_tensor::<i64>()
            .map_err(OrtModelError::runtime)?;
        let slots = shape.get(1).copied().unwrap_or(0).max(0) as usize;
        if shape.len() != 2
            || shape[0] != span as i64
            || char_shape.as_ref() != shape.as_ref()
            || values.len() != span * slots
            || ids.len() != span * slots
        {
            return Err(OrtModelError::OutputShape {
                shape: shape.to_vec(),
                values: values.len(),
                expected: span * slots,
            });
        }
        let mut lattice = Vec::with_capacity(span);
        for position in 0..span {
            let row = position * slots..(position + 1) * slots;
            let mut choices = ids[row.clone()]
                .iter()
                .zip(&values[row])
                .filter(|(id, value)| **id > BEGIN && value.is_finite() && **value > -1.0e3)
                .filter_map(|(id, value)| {
                    let character = *self.names.get(usize::try_from(*id).ok()?)?;
                    (character != '\0').then_some((character, *value))
                })
                .collect::<Vec<_>>();
            choices.sort_by(|left, right| right.1.total_cmp(&left.1));
            lattice.push(choices);
        }
        Ok(Some(lattice))
    }

    /// Whether every syllable is in the model's inventory.
    pub fn knows_syllables(&self, syllables: &[&str]) -> bool {
        syllables
            .iter()
            .all(|syllable| self.syllables.contains_key(*syllable))
    }

    /// Whether every character of `text` is in the model's vocabulary; a character outside it
    /// is scored at the floor whatever its syllable.
    pub fn knows_characters(&self, text: &str) -> bool {
        text.chars()
            .all(|character| self.characters.contains_key(&character))
    }

    /// Scores of candidates that all read as `syllables` (one character per syllable) after the
    /// editor context.
    pub fn score(
        &mut self,
        context: &str,
        syllables: &[&str],
        candidates: &[&str],
    ) -> Result<Vec<PinyinToCharacterScore>, OrtModelError> {
        let Self {
            session,
            characters,
            syllables: inventory,
            ..
        } = self;
        score_tree(
            session, characters, inventory, context, syllables, candidates,
        )
    }

    /// The right-to-left graph's scores of the same candidates (each read from its end; the context
    /// stays the text before the span); `None` without that graph.
    pub fn score_reverse(
        &mut self,
        context: &str,
        syllables: &[&str],
        candidates: &[&str],
    ) -> Result<Option<Vec<PinyinToCharacterScore>>, OrtModelError> {
        let Self {
            reverse,
            characters,
            syllables: inventory,
            ..
        } = self;
        let Some(session) = reverse.as_mut() else {
            return Ok(None);
        };
        let syllables = syllables.iter().rev().copied().collect::<Vec<_>>();
        let candidates = candidates
            .iter()
            .map(|candidate| candidate.chars().rev().collect::<String>())
            .collect::<Vec<_>>();
        let candidates = candidates.iter().map(String::as_str).collect::<Vec<_>>();
        score_tree(
            session,
            characters,
            inventory,
            context,
            &syllables,
            &candidates,
        )
        .map(Some)
    }
}

/// Sum of edge log probabilities of every candidate in one prefix-tree pass of a scoring graph.
fn score_tree(
    session: &mut Session,
    characters: &HashMap<char, i64>,
    inventory: &HashMap<String, i64>,
    context: &str,
    syllables: &[&str],
    candidates: &[&str],
) -> Result<Vec<PinyinToCharacterScore>, OrtModelError> {
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let span = syllables.len();
    if span == 0
        || span > MAX_P2C_SYLLABLES
        || candidates.len() > MAX_P2C_CANDIDATES
        || candidates
            .iter()
            .any(|candidate| candidate.chars().count() != span)
    {
        return Err(OrtModelError::RequestExceedsModelShape);
    }
    let syllables = syllables
        .iter()
        .map(|syllable| inventory.get(*syllable).copied())
        .collect::<Option<Vec<_>>>()
        .ok_or(OrtModelError::RequestExceedsModelShape)?;
    let mut context = tokenize_context(context, characters);
    // ONNX Runtime takes no empty tensor: without a context one padding token stands in, and no
    // query sees it (training masks padding keys the same way).
    let padded = context.is_empty();
    if padded {
        context.push(PADDING);
    }
    let candidates = candidates
        .iter()
        .map(|candidate| {
            candidate
                .chars()
                .map(|character| characters.get(&character).copied().unwrap_or(UNKNOWN))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let tree = Tree::build(&syllables, &candidates);
    let prefix = 1 + context.len() + span;
    let tokens = prefix + tree.node_previous.len();
    let nodes = tree.node_previous.len();
    let edges = tree.edge_node.len();
    let outputs = session
        .run(ort::inputs! {
            "context" => Tensor::from_array(([1, context.len()], context)).map_err(OrtModelError::runtime)?,
            "syllables" => Tensor::from_array(([1, span], syllables)).map_err(OrtModelError::runtime)?,
            "node_previous" => Tensor::from_array(([nodes], tree.node_previous.clone())).map_err(OrtModelError::runtime)?,
            "node_syllable" => Tensor::from_array(([nodes], tree.node_syllable.clone())).map_err(OrtModelError::runtime)?,
            "node_offset" => Tensor::from_array(([nodes], tree.node_offset.clone())).map_err(OrtModelError::runtime)?,
            "allowed" => Tensor::from_array(([1, 1, tokens, tokens], tree.allowed(prefix, padded))).map_err(OrtModelError::runtime)?,
            "edge_node" => Tensor::from_array(([edges], tree.edge_node.clone())).map_err(OrtModelError::runtime)?,
            "edge_char" => Tensor::from_array(([edges], tree.edge_char.clone())).map_err(OrtModelError::runtime)?,
        })
        .map_err(OrtModelError::runtime)?;
    let (shape, values) = outputs
        .get(OUTPUTS[0].0)
        .ok_or(OrtModelError::MissingScoresOutput)?
        .try_extract_tensor::<f32>()
        .map_err(OrtModelError::runtime)?;
    let (member_shape, members) = outputs
        .get(OUTPUTS[1].0)
        .ok_or(OrtModelError::MissingScoresOutput)?
        .try_extract_tensor::<bool>()
        .map_err(OrtModelError::runtime)?;
    if shape.as_ref() != [edges as i64]
        || member_shape.as_ref() != [edges as i64]
        || values.len() != edges
        || members.len() != edges
    {
        return Err(OrtModelError::OutputShape {
            shape: shape.to_vec(),
            values: values.len(),
            expected: edges,
        });
    }
    if values
        .iter()
        .any(|value| !value.is_finite() || *value > 0.0)
    {
        return Err(OrtModelError::InvalidModelOutput(
            "edge log probabilities must be finite and non-positive".to_owned(),
        ));
    }
    Ok(tree
        .paths
        .iter()
        .map(|path| PinyinToCharacterScore {
            log_probability: path.iter().map(|edge| values[*edge]).sum(),
            floored: path.iter().filter(|edge| !members[**edge]).count(),
        })
        .collect())
}

/// A scoring graph with the prefix-tree schema.
fn scoring_session(model: &Path, threads: usize) -> Result<Session, OrtModelError> {
    let session = session(model, threads)?;
    let inputs_valid = session.inputs().len() == INPUTS.len()
        && session
            .inputs()
            .iter()
            .zip(INPUTS)
            .all(|(input, (name, element, rank))| {
                input.name() == name && tensor_schema_matches(input.dtype(), element, rank, &[])
            });
    let outputs_valid = session.outputs().len() == OUTPUTS.len()
        && session
            .outputs()
            .iter()
            .zip(OUTPUTS)
            .all(|(output, (name, element))| {
                output.name() == name && tensor_schema_matches(output.dtype(), element, 1, &[])
            });
    if !inputs_valid || !outputs_valid {
        return Err(OrtModelError::InvalidSessionSchema);
    }
    Ok(session)
}

fn session(model: &Path, threads: usize) -> Result<Session, OrtModelError> {
    Session::builder()
        .map_err(OrtModelError::runtime)?
        .with_intra_threads(threads)
        .map_err(OrtModelError::runtime)?
        .with_inter_threads(1)
        .map_err(OrtModelError::runtime)?
        .with_parallel_execution(false)
        .map_err(OrtModelError::runtime)?
        .with_intra_op_spinning(false)
        .map_err(OrtModelError::runtime)?
        .with_inter_op_spinning(false)
        .map_err(OrtModelError::runtime)?
        .with_optimization_level(GraphOptimizationLevel::All)
        .map_err(OrtModelError::runtime)?
        .commit_from_file(model)
        .map_err(OrtModelError::runtime)
}

type Ids = (HashMap<char, i64>, HashMap<String, i64>);

fn vocabulary_ids(vocabulary: &Vocabulary) -> Result<Ids, OrtModelError> {
    let tokens = &vocabulary.characters;
    if tokens.len() <= SPECIALS.len()
        || tokens.len() > MAX_VOCABULARY
        || tokens[..SPECIALS.len()] != SPECIALS
        || vocabulary.syllables.len() < 2
        || vocabulary.syllables.len() > MAX_SYLLABLE_INVENTORY
        || vocabulary.syllables[0] != "<none>"
    {
        return Err(OrtModelError::InvalidConfig);
    }
    let mut characters = HashMap::with_capacity(tokens.len());
    for (index, token) in tokens.iter().enumerate().skip(SPECIALS.len()) {
        let mut letters = token.chars();
        let (Some(character), None) = (letters.next(), letters.next()) else {
            return Err(OrtModelError::InvalidConfig);
        };
        let id = i64::try_from(index).map_err(|_| OrtModelError::InvalidConfig)?;
        if !han(character) || characters.insert(character, id).is_some() {
            return Err(OrtModelError::InvalidConfig);
        }
    }
    let mut syllables = HashMap::with_capacity(vocabulary.syllables.len());
    for (index, syllable) in vocabulary.syllables.iter().enumerate().skip(1) {
        let id = i64::try_from(index).map_err(|_| OrtModelError::InvalidConfig)?;
        if syllable.is_empty()
            || !syllable.bytes().all(|byte| byte.is_ascii_lowercase())
            || syllables.insert(syllable.clone(), id).is_some()
        {
            return Err(OrtModelError::InvalidConfig);
        }
    }
    Ok((characters, syllables))
}

/// The current sentence of the editor context: Han characters, one separator for every other
/// non-Han run after the first Han character; the last 64 tokens (training-time rule).
fn tokenize_context(context: &str, ids: &HashMap<char, i64>) -> Vec<i64> {
    let sentence = context.rsplit(SENTENCE_MARKS).next().unwrap_or("");
    let mut tokens = Vec::new();
    for character in sentence.chars() {
        if han(character) {
            tokens.push(ids.get(&character).copied().unwrap_or(UNKNOWN));
        } else if tokens.last().is_some_and(|last| *last != SEPARATOR) {
            tokens.push(SEPARATOR);
        }
    }
    tokens.split_off(tokens.len().saturating_sub(MAX_P2C_CONTEXT_TOKENS))
}

#[derive(Debug, PartialEq)]
struct Tree {
    node_previous: Vec<i64>,
    node_syllable: Vec<i64>,
    node_offset: Vec<i64>,
    parent: Vec<Option<usize>>,
    edge_node: Vec<i64>,
    edge_char: Vec<i64>,
    /// Edge indices of each candidate's characters.
    paths: Vec<Vec<usize>>,
}

impl Tree {
    /// The empty prefix, then every distinct candidate prefix shorter than the span; one edge per
    /// distinct (prefix, next character).
    fn build(syllables: &[i64], candidates: &[Vec<i64>]) -> Self {
        let mut tree = Self {
            node_previous: vec![BEGIN],
            node_syllable: vec![syllables[0]],
            node_offset: vec![0],
            parent: vec![None],
            edge_node: Vec::new(),
            edge_char: Vec::new(),
            paths: Vec::with_capacity(candidates.len()),
        };
        let mut edges = HashMap::<(usize, i64), usize>::new();
        let mut children = HashMap::<(usize, i64), usize>::new();
        for candidate in candidates {
            let (mut node, mut path) = (0, Vec::with_capacity(candidate.len()));
            for (depth, &character) in candidate.iter().enumerate() {
                let edge = *edges.entry((node, character)).or_insert_with(|| {
                    tree.edge_node.push(node as i64);
                    tree.edge_char.push(character);
                    tree.edge_node.len() - 1
                });
                path.push(edge);
                if depth + 1 < candidate.len() {
                    node = *children.entry((node, character)).or_insert_with(|| {
                        tree.node_previous.push(character);
                        tree.node_syllable.push(syllables[depth + 1]);
                        tree.node_offset.push(depth as i64 + 1);
                        tree.parent.push(Some(node));
                        tree.node_previous.len() - 1
                    });
                }
            }
            tree.paths.push(path);
        }
        tree
    }

    /// Row-major [query, key] over the context and syllables (`prefix` tokens, all visible except
    /// the padding token after the leading CLS when `padded`) and the nodes, which also see their
    /// ancestors and themselves.
    fn allowed(&self, prefix: usize, padded: bool) -> Vec<bool> {
        let total = prefix + self.node_previous.len();
        let mut allowed = vec![false; total * total];
        for query in 0..total {
            allowed[query * total..query * total + prefix].fill(true);
            if padded {
                allowed[query * total + 1] = false;
            }
        }
        for node in 0..self.node_previous.len() {
            let mut ancestor = Some(node);
            while let Some(key) = ancestor {
                allowed[(prefix + node) * total + prefix + key] = true;
                ancestor = self.parent[key];
            }
        }
        allowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> HashMap<char, i64> {
        "我们他她怀上了"
            .chars()
            .enumerate()
            .map(|(index, character)| (character, 4 + index as i64))
            .collect()
    }

    #[test]
    fn context_keeps_the_current_sentence_like_the_reference() {
        let ids = ids();
        assert_eq!(tokenize_context("", &ids), Vec::<i64>::new());
        // Leading non-Han text adds no separator; later runs add one each.
        assert_eq!(
            tokenize_context("，我们 ab，他", &ids),
            [4, 5, SEPARATOR, 6]
        );
        assert_eq!(
            tokenize_context("她怀上了。我们，", &ids),
            [4, 5, SEPARATOR]
        );
        assert_eq!(tokenize_context("我龘", &ids), [4, UNKNOWN]);
        let long = "我".repeat(100);
        assert_eq!(tokenize_context(&long, &ids).len(), MAX_P2C_CONTEXT_TOKENS);
    }

    #[test]
    fn candidates_share_prefix_nodes_and_edges() {
        // Syllables ta huai shang le (ids 10..14); candidates 她怀上了, 他怀上了, 她怀上.
        let tree = Tree::build(
            &[10, 11, 12, 13],
            &[vec![7, 8, 9, 10], vec![6, 8, 9, 10], vec![7, 8, 9, 10]],
        );
        assert_eq!(tree.node_previous, [BEGIN, 7, 8, 9, 6, 8, 9]);
        assert_eq!(tree.node_syllable, [10, 11, 12, 13, 11, 12, 13]);
        assert_eq!(tree.node_offset, [0, 1, 2, 3, 1, 2, 3]);
        assert_eq!(tree.edge_node, [0, 1, 2, 3, 0, 4, 5, 6]);
        assert_eq!(
            tree.paths,
            [vec![0, 1, 2, 3], vec![4, 5, 6, 7], vec![0, 1, 2, 3]]
        );
        let prefix = 3;
        let allowed = tree.allowed(prefix, false);
        let total = prefix + tree.node_previous.len();
        let sees = |query: usize| {
            (0..total)
                .filter(|key| allowed[query * total + key])
                .collect::<Vec<_>>()
        };
        // Context/syllable tokens see only each other; node 6 (他怀上) sees its ancestors 0, 4, 5.
        assert_eq!(sees(0), [0, 1, 2]);
        assert_eq!(sees(prefix + 6), [0, 1, 2, 3, 7, 8, 9]);
        assert_eq!(sees(prefix), [0, 1, 2, 3]);
        // A padding context token (index 1) is hidden from every query.
        let padded = tree.allowed(prefix, true);
        assert!((0..total).all(|query| !padded[query * total + 1]));
        assert_eq!(padded[(prefix + 6) * total], true);
    }

    #[test]
    fn vocabulary_requires_special_tokens_han_characters_and_syllables() {
        let characters = SPECIALS
            .iter()
            .map(|token| (*token).to_owned())
            .chain(["我".to_owned(), "们".to_owned()])
            .collect::<Vec<_>>();
        let syllables = ["<none>", "wo", "men"].map(str::to_owned).to_vec();
        let (ids, sounds) = vocabulary_ids(&Vocabulary {
            characters: characters.clone(),
            syllables: syllables.clone(),
        })
        .unwrap();
        assert_eq!((ids.get(&'们'), sounds.get("men")), (Some(&5), Some(&2)));
        let mut bad = characters.clone();
        bad.push("ab".to_owned());
        assert!(
            vocabulary_ids(&Vocabulary {
                characters: bad,
                syllables: syllables.clone()
            })
            .is_err()
        );
        assert!(
            vocabulary_ids(&Vocabulary {
                characters,
                syllables: ["<none>", "Wo"].map(str::to_owned).to_vec()
            })
            .is_err()
        );
    }
}
