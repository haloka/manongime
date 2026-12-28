//! Character Transformer language model for primary-column rescoring in one prefix-tree pass.
//!
//! The package comes from `scripts/export-neural-language-model.py`: one ONNX graph with inputs
//! `tokens`, `positions` (int64 [1, nodes]), `allowed` (bool [1, 1, nodes, nodes]),
//! `edge_parent`, `edge_token` (int64 [edges]) and output `edge_log_prob` (float [edges]), plus a
//! JSON array vocabulary whose first five entries are the special tokens. The editor context is a
//! chain of nodes; candidates form a prefix tree under its last node, so shared prefixes are
//! computed once; every node attends to itself and its ancestors only.
use std::collections::HashMap;
use std::path::Path;

use ort::session::{Session, builder::GraphOptimizationLevel};
use ort::value::{Tensor, TensorElementType};

use super::{
    MODEL_FILE_BYTES_HARD, OrtModelError, initialize_runtime, read_json, tensor_schema_matches,
    validate_regular_file,
};

const SPECIALS: [&str; 5] = ["<pad>", "<unk>", "<bos>", "<eos>", "<sep>"];
const UNKNOWN: i64 = 1;
const BEGIN: i64 = 2;
const END: i64 = 3;
const CLAUSE: i64 = 4;
const MAX_VOCABULARY: usize = 65_536;
/// Editor-context characters kept after `<bos>`, as in training-time candidate scoring.
pub const MAX_NEURAL_CONTEXT_TOKENS: usize = 64;
/// The 128 learned positions must hold the context (65) and the longest candidate.
pub const MAX_NEURAL_CANDIDATE_CHARACTERS: usize = 62;
pub const MAX_NEURAL_CANDIDATES: usize = 16;
/// On-disk ONNX size threshold separating compact (~5M, <=16 MiB) and large-tier (~20M-45M)
/// primary neural models for thread-pool sizing and Stage-2 fusion calibration.
pub const LARGE_NEURAL_MODEL_BYTES: u64 = 16 * 1024 * 1024;

/// Recommends the ORT intra-op thread count for a desktop primary neural model.
///
/// Compact models (`< 16 MiB`) run fastest on `1` thread (avoiding wake-up jitter with spinning
/// disabled); large models (`>= 16 MiB`, e.g. `8L×512d` INT8) cut long-sentence P99 latency by
/// ~35-40% at `4` threads on `>= 8`-core CPUs (or `3` threads on `4..7`-core CPUs).
#[must_use]
pub fn recommended_desktop_threads(model: &Path) -> usize {
    let is_large = std::fs::metadata(model)
        .map(|meta| meta.len() >= LARGE_NEURAL_MODEL_BYTES)
        .unwrap_or(false);
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    recommended_desktop_threads_for(is_large, cpus)
}

#[must_use]
fn recommended_desktop_threads_for(is_large: bool, available_cpus: usize) -> usize {
    if !is_large {
        1
    } else if available_cpus >= 8 {
        4
    } else if available_cpus >= 4 {
        3
    } else {
        1
    }
}
const INPUTS: [(&str, TensorElementType, usize); 5] = [
    ("tokens", TensorElementType::Int64, 2),
    ("positions", TensorElementType::Int64, 2),
    ("allowed", TensorElementType::Bool, 4),
    ("edge_parent", TensorElementType::Int64, 1),
    ("edge_token", TensorElementType::Int64, 1),
];
const OUTPUT: &str = "edge_log_prob";

fn han(character: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&character) || ('\u{4e00}'..='\u{9fff}').contains(&character)
}

/// Prefix, first-edge, and right-boundary closure natural-log probabilities for one candidate,
/// computed in a single zero-extra-node prefix-tree forward pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NeuralClosureScore {
    /// Total prefix log-probability `sum_t ln P(c_t | context, c_<t)`.
    pub prefix: f32,
    /// First character transition log-probability `ln P(c_0 | context)`.
    pub first_edge: f32,
    /// Sentence-final right-boundary log-probability `ln P(<eos> | context, candidate)`.
    pub eos: f32,
    /// Clause-break right-boundary log-probability `ln P(<sep> | context, candidate)`.
    pub sep: f32,
}

impl NeuralClosureScore {
    /// Numerically stable `ln(P(<eos>) + P(<sep>))` clamped to `<= 0.0`.
    #[must_use]
    pub fn eos_or_sep(self) -> f32 {
        log_add_exp(self.eos, self.sep).min(0.0)
    }
}

fn log_add_exp(a: f32, b: f32) -> f32 {
    if a == f32::NEG_INFINITY {
        return b;
    }
    if b == f32::NEG_INFINITY {
        return a;
    }
    let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
    hi + (lo - hi).exp().ln_1p()
}

pub struct NeuralLanguageModel {
    session: Session,
    ids: HashMap<char, i64>,
    model_bytes: u64,
}

impl std::fmt::Debug for NeuralLanguageModel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NeuralLanguageModel")
            .field("vocabulary", &(self.ids.len() + SPECIALS.len()))
            .field("model_bytes", &self.model_bytes)
            .finish_non_exhaustive()
    }
}

impl NeuralLanguageModel {
    #[must_use]
    pub fn model_bytes(&self) -> u64 {
        self.model_bytes
    }

    #[must_use]
    pub fn is_large_tier(&self) -> bool {
        self.model_bytes >= LARGE_NEURAL_MODEL_BYTES
    }

    pub fn load(
        runtime: &Path,
        model: &Path,
        vocabulary: &Path,
        threads: usize,
    ) -> Result<Self, OrtModelError> {
        if !(1..=4).contains(&threads) {
            return Err(OrtModelError::ThreadCount(threads));
        }
        validate_regular_file(runtime, None)?;
        let model_bytes = validate_regular_file(model, Some(MODEL_FILE_BYTES_HARD))?;
        validate_regular_file(vocabulary, None)?;
        let tokens: Vec<String> = read_json(vocabulary)?;
        let ids = vocabulary_ids(&tokens)?;
        initialize_runtime(runtime)?;
        let session = Session::builder()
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
            .map_err(OrtModelError::runtime)?;
        let inputs_valid = session.inputs().len() == INPUTS.len()
            && session
                .inputs()
                .iter()
                .zip(INPUTS)
                .all(|(input, (name, element, rank))| {
                    input.name() == name && tensor_schema_matches(input.dtype(), element, rank, &[])
                });
        let output_valid = session.outputs().len() == 1
            && session.outputs()[0].name() == OUTPUT
            && tensor_schema_matches(
                session.outputs()[0].dtype(),
                TensorElementType::Float32,
                1,
                &[],
            );
        if !inputs_valid || !output_valid {
            return Err(OrtModelError::InvalidSessionSchema);
        }
        Ok(Self {
            session,
            ids,
            model_bytes,
        })
    }

    /// Natural-log probability of each candidate's characters after the last `context_tokens`
    /// (at most `MAX_NEURAL_CONTEXT_TOKENS`) tokens of the editor context.
    pub fn score(
        &mut self,
        context: &str,
        candidates: &[&str],
        context_tokens: usize,
    ) -> Result<Vec<f32>, OrtModelError> {
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let (tree, values) = self.run_prefix_tree(context, candidates, context_tokens, false)?;
        Ok(tree
            .paths
            .iter()
            .map(|path| path.iter().map(|edge| values[*edge]).sum())
            .collect())
    }

    /// Returns `(total_log_prob, first_edge_log_prob)` for each candidate in one prefix-tree pass,
    /// allowing callers to anchor cross-word transitions on the first character without dilution
    /// from deterministic intra-word continuations.
    pub fn score_with_first_edge(
        &mut self,
        context: &str,
        candidates: &[&str],
        context_tokens: usize,
    ) -> Result<Vec<(f32, f32)>, OrtModelError> {
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let (tree, values) = self.run_prefix_tree(context, candidates, context_tokens, false)?;
        Ok(tree
            .paths
            .iter()
            .map(|path| {
                let total = path.iter().map(|edge| values[*edge]).sum();
                let first_edge = path.first().map_or(f32::NEG_INFINITY, |&edge| values[edge]);
                (total, first_edge)
            })
            .collect())
    }

    /// Returns prefix, first-edge, `<eos>`, and `<sep>` right-boundary closure log-probabilities
    /// for each candidate in one prefix-tree pass with zero extra Transformer nodes.
    ///
    /// Keeps [`Self::score`] semantics completely unchanged (pure prefix probability) so callers
    /// performing differential right-context scoring (`score(cand + right) - score(cand)`) remain
    /// unaffected.
    pub fn score_with_closure(
        &mut self,
        context: &str,
        candidates: &[&str],
        context_tokens: usize,
    ) -> Result<Vec<NeuralClosureScore>, OrtModelError> {
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let (tree, values) = self.run_prefix_tree(context, candidates, context_tokens, true)?;
        Ok(tree
            .paths
            .iter()
            .zip(tree.eos_edges.iter().zip(tree.sep_edges.iter()))
            .map(|(path, (&eos_edge, &sep_edge))| {
                let prefix = path.iter().map(|edge| values[*edge]).sum();
                let first_edge = path.first().map_or(f32::NEG_INFINITY, |&edge| values[edge]);
                NeuralClosureScore {
                    prefix,
                    first_edge,
                    eos: values[eos_edge],
                    sep: values[sep_edge],
                }
            })
            .collect())
    }

    fn run_prefix_tree(
        &mut self,
        context: &str,
        candidates: &[&str],
        context_tokens: usize,
        include_closure: bool,
    ) -> Result<(PrefixTree, Vec<f32>), OrtModelError> {
        if candidates.len() > MAX_NEURAL_CANDIDATES
            || candidates.iter().any(|candidate| {
                candidate.is_empty() || candidate.chars().count() > MAX_NEURAL_CANDIDATE_CHARACTERS
            })
        {
            return Err(OrtModelError::RequestExceedsModelShape);
        }
        let context = tokenize_context(
            context,
            &self.ids,
            context_tokens.min(MAX_NEURAL_CONTEXT_TOKENS),
        );
        let candidates = candidates
            .iter()
            .map(|candidate| {
                candidate
                    .chars()
                    .map(|character| self.ids.get(&character).copied().unwrap_or(UNKNOWN))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let tree = if include_closure {
            PrefixTree::build_with_closure(&context, &candidates)
        } else {
            PrefixTree::build(&context, &candidates)
        };
        let nodes = tree.tokens.len();
        let edges = tree.edge_parent.len();
        let outputs = self
            .session
            .run(ort::inputs! {
                "tokens" => Tensor::from_array(([1, nodes], tree.tokens.clone())).map_err(OrtModelError::runtime)?,
                "positions" => Tensor::from_array(([1, nodes], tree.positions.clone())).map_err(OrtModelError::runtime)?,
                "allowed" => Tensor::from_array(([1, 1, nodes, nodes], tree.allowed())).map_err(OrtModelError::runtime)?,
                "edge_parent" => Tensor::from_array(([edges], tree.edge_parent.clone())).map_err(OrtModelError::runtime)?,
                "edge_token" => Tensor::from_array(([edges], tree.edge_token.clone())).map_err(OrtModelError::runtime)?,
            })
            .map_err(OrtModelError::runtime)?;
        let output = outputs
            .get(OUTPUT)
            .ok_or(OrtModelError::MissingScoresOutput)?;
        let (shape, values) = output
            .try_extract_tensor::<f32>()
            .map_err(OrtModelError::runtime)?;
        if shape.as_ref() != [edges as i64] || values.len() != edges {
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
        Ok((tree, values.to_vec()))
    }
}

fn vocabulary_ids(tokens: &[String]) -> Result<HashMap<char, i64>, OrtModelError> {
    if tokens.len() <= SPECIALS.len()
        || tokens.len() > MAX_VOCABULARY
        || tokens[..SPECIALS.len()] != SPECIALS
    {
        return Err(OrtModelError::InvalidConfig);
    }
    let mut ids = HashMap::with_capacity(tokens.len());
    for (index, token) in tokens.iter().enumerate().skip(SPECIALS.len()) {
        let mut characters = token.chars();
        let (Some(character), None) = (characters.next(), characters.next()) else {
            return Err(OrtModelError::InvalidConfig);
        };
        let id = i64::try_from(index).map_err(|_| OrtModelError::InvalidConfig)?;
        if !han(character) || ids.insert(character, id).is_some() {
            return Err(OrtModelError::InvalidConfig);
        }
    }
    Ok(ids)
}

/// `<bos>`, Han characters, `<eos><bos>` after sentence-final marks and one `<sep>` for any other
/// non-Han run; the last `limit + 1` tokens are kept (training-time rule with `limit` 64).
fn tokenize_context(context: &str, ids: &HashMap<char, i64>, limit: usize) -> Vec<i64> {
    let mut tokens = vec![BEGIN];
    for character in context.chars() {
        if han(character) {
            tokens.push(ids.get(&character).copied().unwrap_or(UNKNOWN));
        } else if matches!(
            character,
            '。' | '！' | '？' | '!' | '?' | '；' | ';' | '\n' | '\r'
        ) {
            if tokens.last() != Some(&BEGIN) {
                tokens.extend([END, BEGIN]);
            }
        } else if !matches!(tokens.last(), Some(&CLAUSE) | Some(&BEGIN)) {
            tokens.push(CLAUSE);
        }
    }
    tokens.split_off(tokens.len().saturating_sub(limit + 1))
}

#[derive(Debug, PartialEq)]
struct PrefixTree {
    tokens: Vec<i64>,
    positions: Vec<i64>,
    parent: Vec<Option<usize>>,
    edge_parent: Vec<i64>,
    edge_token: Vec<i64>,
    /// Edge indices of each candidate's characters.
    paths: Vec<Vec<usize>>,
    /// Edge index for `ln P(<eos> | context, candidate)` when built with closure.
    eos_edges: Vec<usize>,
    /// Edge index for `ln P(<sep> | context, candidate)` when built with closure.
    sep_edges: Vec<usize>,
}

impl PrefixTree {
    fn build(context: &[i64], candidates: &[Vec<i64>]) -> Self {
        Self::build_inner(context, candidates, false)
    }

    fn build_with_closure(context: &[i64], candidates: &[Vec<i64>]) -> Self {
        Self::build_inner(context, candidates, true)
    }

    fn build_inner(context: &[i64], candidates: &[Vec<i64>], include_closure: bool) -> Self {
        let mut tokens = context.to_vec();
        let mut positions = (0..context.len() as i64).collect::<Vec<_>>();
        let mut parent = (0..context.len())
            .map(|node| node.checked_sub(1))
            .collect::<Vec<_>>();
        let mut children = HashMap::<(usize, i64), usize>::new();
        let mut node_paths = Vec::with_capacity(candidates.len());
        let mut leaf_nodes = Vec::with_capacity(candidates.len());
        let root = context.len() - 1;
        for candidate in candidates {
            let (mut node, mut path) = (root, Vec::with_capacity(candidate.len()));
            for &token in candidate {
                node = *children.entry((node, token)).or_insert_with(|| {
                    tokens.push(token);
                    positions.push(positions[node] + 1);
                    parent.push(Some(node));
                    tokens.len() - 1
                });
                path.push(node);
            }
            node_paths.push(path);
            leaf_nodes.push(node);
        }
        let first_edge = context.len();
        let mut edge_parent: Vec<i64> = (first_edge..tokens.len())
            .map(|node| parent[node].expect("candidate node has a parent") as i64)
            .collect();
        let mut edge_token = tokens[first_edge..].to_vec();
        let paths = node_paths
            .into_iter()
            .map(|path| path.into_iter().map(|node| node - first_edge).collect())
            .collect();
        let mut eos_edges = Vec::new();
        let mut sep_edges = Vec::new();
        if include_closure {
            eos_edges.reserve(leaf_nodes.len());
            sep_edges.reserve(leaf_nodes.len());
            let mut closure_by_leaf = HashMap::<usize, (usize, usize)>::with_capacity(leaf_nodes.len());
            for leaf in leaf_nodes {
                let (eos_idx, sep_idx) = *closure_by_leaf.entry(leaf).or_insert_with(|| {
                    let eos_idx = edge_parent.len();
                    edge_parent.push(leaf as i64);
                    edge_token.push(END);
                    let sep_idx = edge_parent.len();
                    edge_parent.push(leaf as i64);
                    edge_token.push(CLAUSE);
                    (eos_idx, sep_idx)
                });
                eos_edges.push(eos_idx);
                sep_edges.push(sep_idx);
            }
        }
        Self {
            tokens,
            positions,
            parent,
            edge_parent,
            edge_token,
            paths,
            eos_edges,
            sep_edges,
        }
    }

    /// Row-major [query node, key node]: a node sees itself and its ancestors.
    fn allowed(&self) -> Vec<bool> {
        let nodes = self.tokens.len();
        let mut allowed = vec![false; nodes * nodes];
        for node in 0..nodes {
            let mut ancestor = Some(node);
            while let Some(key) = ancestor {
                allowed[node * nodes + key] = true;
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
        "我们一已开奖"
            .chars()
            .enumerate()
            .map(|(index, character)| (character, 5 + index as i64))
            .collect()
    }

    #[test]
    fn context_follows_the_training_tokenization() {
        let ids = ids();
        assert_eq!(
            tokenize_context("", &ids, MAX_NEURAL_CONTEXT_TOKENS),
            [BEGIN]
        );
        assert_eq!(
            tokenize_context("我们，开。奖x", &ids, MAX_NEURAL_CONTEXT_TOKENS),
            [BEGIN, 5, 6, CLAUSE, 9, END, BEGIN, 10, CLAUSE]
        );
        assert_eq!(
            tokenize_context("。。", &ids, MAX_NEURAL_CONTEXT_TOKENS),
            [BEGIN]
        );
        assert_eq!(
            tokenize_context("我龘", &ids, MAX_NEURAL_CONTEXT_TOKENS),
            [BEGIN, 5, UNKNOWN]
        );
        let long = "我".repeat(100);
        let tokens = tokenize_context(&long, &ids, MAX_NEURAL_CONTEXT_TOKENS);
        assert_eq!(tokens.len(), MAX_NEURAL_CONTEXT_TOKENS + 1);
        assert!(tokens.iter().all(|token| *token == 5));
        // A shorter limit keeps the same tail.
        assert_eq!(tokenize_context("我们，开", &ids, 2), [6, CLAUSE, 9]);
        assert_eq!(tokenize_context(&long, &ids, 16).len(), 17);
    }

    #[test]
    fn candidates_share_prefix_nodes_and_see_only_their_ancestors() {
        // Context [<bos>, 我]; candidates 一开奖, 一开, 已开.
        let tree = PrefixTree::build(&[BEGIN, 5], &[vec![7, 9, 10], vec![7, 9], vec![8, 9]]);
        assert_eq!(tree.tokens, [BEGIN, 5, 7, 9, 10, 8, 9]);
        assert_eq!(tree.positions, [0, 1, 2, 3, 4, 2, 3]);
        assert_eq!(tree.edge_parent, [1, 2, 3, 1, 5]);
        assert_eq!(tree.edge_token, [7, 9, 10, 8, 9]);
        assert_eq!(tree.paths, [vec![0, 1, 2], vec![0, 1], vec![3, 4]]);
        let allowed = tree.allowed();
        let nodes = tree.tokens.len();
        let sees = |query: usize| {
            (0..nodes)
                .filter(|key| allowed[query * nodes + key])
                .collect::<Vec<_>>()
        };
        assert_eq!(sees(4), [0, 1, 2, 3, 4]);
        assert_eq!(sees(6), [0, 1, 5, 6]);
        assert_eq!(sees(0), [0]);
        // First edge of each path always indexes the root->first-character transition.
        let root_node = 1_i64;
        for path in &tree.paths {
            let first_edge = path[0];
            assert_eq!(tree.edge_parent[first_edge], root_node);
        }
        assert_eq!(tree.edge_token[tree.paths[0][0]], 7);
        assert_eq!(tree.edge_token[tree.paths[1][0]], 7);
        assert_eq!(tree.edge_token[tree.paths[2][0]], 8);
    }

    #[test]
    fn closure_tree_adds_zero_transformer_nodes_and_deduplicates_leaves() {
        // Context [<bos>, 我]; candidates 一开奖, 一开, 已开, 一开 (duplicate leaf).
        let base = PrefixTree::build(
            &[BEGIN, 5],
            &[vec![7, 9, 10], vec![7, 9], vec![8, 9], vec![7, 9]],
        );
        let closed = PrefixTree::build_with_closure(
            &[BEGIN, 5],
            &[vec![7, 9, 10], vec![7, 9], vec![8, 9], vec![7, 9]],
        );
        assert_eq!(closed.tokens, base.tokens);
        assert_eq!(closed.positions, base.positions);
        assert_eq!(closed.parent, base.parent);
        assert_eq!(closed.allowed(), base.allowed());
        assert_eq!(closed.paths, base.paths);
        // 5 prefix edges + 3 unique leaves * 2 closure edges = 11 edges total.
        assert_eq!(base.edge_parent.len(), 5);
        assert_eq!(closed.edge_parent.len(), 11);
        assert_eq!(closed.edge_token.len(), 11);
        // Leaf nodes: 一开奖 -> 4, 一开 -> 3, 已开 -> 6, duplicate 一开 -> 3.
        assert_eq!(closed.eos_edges, [5, 7, 9, 7]);
        assert_eq!(closed.sep_edges, [6, 8, 10, 8]);
        assert_eq!(closed.edge_parent[5], 4);
        assert_eq!(closed.edge_token[5], END);
        assert_eq!(closed.edge_parent[6], 4);
        assert_eq!(closed.edge_token[6], CLAUSE);
        assert_eq!(closed.edge_parent[7], 3);
        assert_eq!(closed.edge_token[7], END);
        assert_eq!(closed.edge_parent[8], 3);
        assert_eq!(closed.edge_token[8], CLAUSE);
        assert_eq!(closed.edge_parent[9], 6);
        assert_eq!(closed.edge_token[9], END);
        assert_eq!(closed.edge_parent[10], 6);
        assert_eq!(closed.edge_token[10], CLAUSE);

        // `eos_or_sep` matches exact ln(exp(a) + exp(b)) and handles -inf cleanly.
        let s = NeuralClosureScore {
            prefix: -10.0,
            first_edge: -2.0,
            eos: -1.5,
            sep: -2.0,
        };
        let expected = ((-1.5_f32).exp() + (-2.0_f32).exp()).ln();
        assert!((s.eos_or_sep() - expected).abs() < 1e-6);
        let extreme = NeuralClosureScore {
            prefix: -1.0,
            first_edge: -1.0,
            eos: f32::NEG_INFINITY,
            sep: -3.25,
        };
        assert_eq!(extreme.eos_or_sep(), -3.25);
        let near_one = NeuralClosureScore {
            prefix: -1.0,
            first_edge: -1.0,
            eos: -std::f32::consts::LN_2,
            sep: -std::f32::consts::LN_2,
        };
        assert!(near_one.eos_or_sep() <= 0.0 && near_one.eos_or_sep() > -1e-5);
    }

    #[test]
    fn vocabulary_requires_special_tokens_and_single_han_characters() {
        let mut tokens = SPECIALS.map(str::to_owned).to_vec();
        tokens.extend(["我".to_owned(), "们".to_owned()]);
        assert_eq!(vocabulary_ids(&tokens).unwrap().get(&'们'), Some(&6));
        tokens.push("ab".to_owned());
        assert!(vocabulary_ids(&tokens).is_err());
        assert!(vocabulary_ids(&["<pad>".to_owned()]).is_err());
    }

    #[test]
    fn recommended_desktop_threads_scales_only_for_large_models() {
        assert_eq!(recommended_desktop_threads_for(false, 20), 1);
        assert_eq!(recommended_desktop_threads_for(false, 4), 1);
        assert_eq!(recommended_desktop_threads_for(true, 2), 1);
        assert_eq!(recommended_desktop_threads_for(true, 4), 3);
        assert_eq!(recommended_desktop_threads_for(true, 8), 4);
        assert_eq!(recommended_desktop_threads_for(true, 20), 4);
    }

    #[test]
    fn load_rejects_thread_counts_outside_one_to_four() {
        let dummy = Path::new("nonexistent");
        assert_eq!(
            NeuralLanguageModel::load(dummy, dummy, dummy, 0).unwrap_err(),
            OrtModelError::ThreadCount(0)
        );
        assert_eq!(
            NeuralLanguageModel::load(dummy, dummy, dummy, 5).unwrap_err(),
            OrtModelError::ThreadCount(5)
        );
    }
}
