//! Bidirectional character + BMES word-boundary Transformer with `PathSequence` statistical
//! features for scoring multi-word composed phrase plausibility in one batched pass (docs/164).
//!
//! Distilled offline from an Apache-2.0 teacher LLM on homophone confusion groups; strictly
//! restricted at runtime to multi-word composed candidates (`terms.len() >= 2`), never scoring
//! single characters or single dictionary entries.
use std::collections::HashMap;
use std::path::Path;

use ort::session::{Session, builder::GraphOptimizationLevel};
use ort::value::{Tensor, TensorElementType};

use super::{
    OrtModelError, initialize_runtime, read_json, tensor_schema_matches, validate_regular_file,
};

const PLAUSIBILITY_FILE_BYTES_HARD: u64 = 8 * 1024 * 1024;
const SPECIALS: [&str; 5] = ["<pad>", "<unk>", "<bos>", "<eos>", "<sep>"];
const PAD: i64 = 0;
const UNKNOWN: i64 = 1;
const BEGIN: i64 = 2;
const END: i64 = 3;
const CLAUSE: i64 = 4;
const MAX_VOCABULARY: usize = 65_536;

pub const MAX_PLAUSIBILITY_CONTEXT_CHARS: usize = 12;
pub const MAX_PLAUSIBILITY_CANDIDATE_CHARS: usize = 16;
pub const MAX_PLAUSIBILITY_SEQ_LEN: usize =
    1 + MAX_PLAUSIBILITY_CONTEXT_CHARS + 1 + MAX_PLAUSIBILITY_CANDIDATE_CHARS + 1;
pub const MAX_PLAUSIBILITY_CANDIDATES: usize = 16;
pub const PLAUSIBILITY_STAT_DIM: usize = 8;

const ROLE_PAD: i64 = 0;
const ROLE_CTX: i64 = 1;
const ROLE_S: i64 = 2;
const ROLE_B: i64 = 3;
const ROLE_M: i64 = 4;
const ROLE_E: i64 = 5;
const ROLE_EOS: i64 = 6;

const INPUTS: [(&str, TensorElementType, usize); 3] = [
    ("char_ids", TensorElementType::Int64, 2),
    ("bmes_ids", TensorElementType::Int64, 2),
    ("stat_features", TensorElementType::Float32, 2),
];
const OUTPUT: &str = "plausibility";

fn han(character: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&character) || ('\u{4e00}'..='\u{9fff}').contains(&character)
}

#[derive(Clone, Copy, Debug)]
pub struct PhrasePlausibilityItem<'a> {
    pub text: &'a str,
    pub terms: &'a [String],
    pub stats: [f32; PLAUSIBILITY_STAT_DIM],
}

pub struct PhrasePlausibilityModel {
    session: Session,
    ids: HashMap<char, i64>,
}

impl std::fmt::Debug for PhrasePlausibilityModel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PhrasePlausibilityModel")
            .field("vocabulary", &(self.ids.len() + SPECIALS.len()))
            .finish_non_exhaustive()
    }
}

impl PhrasePlausibilityModel {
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
        validate_regular_file(model, Some(PLAUSIBILITY_FILE_BYTES_HARD))?;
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
        Ok(Self { session, ids })
    }

    pub fn score(
        &mut self,
        context: &str,
        items: &[PhrasePlausibilityItem<'_>],
    ) -> Result<Vec<f32>, OrtModelError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        if items.len() > MAX_PLAUSIBILITY_CANDIDATES
            || items.iter().any(|item| item.text.is_empty())
        {
            return Err(OrtModelError::RequestExceedsModelShape);
        }
        let ctx_chars = context_han_tail(context, MAX_PLAUSIBILITY_CONTEXT_CHARS);
        let batch = items.len();
        let mut encoded = Vec::with_capacity(batch);
        let mut max_len = 1_usize;
        for item in items {
            let (seq, roles) = encode_sequence(&self.ids, &ctx_chars, item.text, item.terms);
            max_len = max_len.max(seq.len());
            encoded.push((seq, roles));
        }
        let mut char_ids = vec![PAD; batch * max_len];
        let mut bmes_ids = vec![ROLE_PAD; batch * max_len];
        let mut stat_features = vec![0.0_f32; batch * PLAUSIBILITY_STAT_DIM];
        for (row, ((seq, roles), item)) in encoded.iter().zip(items).enumerate() {
            let start = row * max_len;
            char_ids[start..start + seq.len()].copy_from_slice(seq);
            bmes_ids[start..start + roles.len()].copy_from_slice(roles);
            let stat_start = row * PLAUSIBILITY_STAT_DIM;
            stat_features[stat_start..stat_start + PLAUSIBILITY_STAT_DIM]
                .copy_from_slice(&item.stats);
        }
        let outputs = self
            .session
            .run(ort::inputs! {
                "char_ids" => Tensor::from_array(([batch, max_len], char_ids)).map_err(OrtModelError::runtime)?,
                "bmes_ids" => Tensor::from_array(([batch, max_len], bmes_ids)).map_err(OrtModelError::runtime)?,
                "stat_features" => Tensor::from_array(([batch, PLAUSIBILITY_STAT_DIM], stat_features)).map_err(OrtModelError::runtime)?,
            })
            .map_err(OrtModelError::runtime)?;
        let output = outputs
            .get(OUTPUT)
            .ok_or(OrtModelError::MissingScoresOutput)?;
        let (shape, values) = output
            .try_extract_tensor::<f32>()
            .map_err(OrtModelError::runtime)?;
        if shape.as_ref() != [batch as i64] || values.len() != batch {
            return Err(OrtModelError::OutputShape {
                shape: shape.to_vec(),
                values: values.len(),
                expected: batch,
            });
        }
        if values.iter().any(|value| !value.is_finite()) {
            return Err(OrtModelError::InvalidModelOutput(
                "phrase plausibility scores must be finite".to_owned(),
            ));
        }
        Ok(values.to_vec())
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

fn context_han_tail(context: &str, limit: usize) -> Vec<char> {
    let mut chars = context
        .chars()
        .filter(|&c| han(c))
        .rev()
        .take(limit)
        .collect::<Vec<_>>();
    chars.reverse();
    chars
}

fn encode_sequence(
    ids: &HashMap<char, i64>,
    ctx_chars: &[char],
    text: &str,
    terms: &[String],
) -> (Vec<i64>, Vec<i64>) {
    let cand_chars = text
        .chars()
        .take(MAX_PLAUSIBILITY_CANDIDATE_CHARS)
        .collect::<Vec<_>>();
    let total = 1 + ctx_chars.len() + 1 + cand_chars.len() + 1;
    debug_assert!(total <= MAX_PLAUSIBILITY_SEQ_LEN);
    let mut seq_ids = Vec::with_capacity(total);
    let mut role_ids = Vec::with_capacity(total);

    seq_ids.push(BEGIN);
    role_ids.push(ROLE_CTX);
    for &c in ctx_chars {
        seq_ids.push(ids.get(&c).copied().unwrap_or(UNKNOWN));
        role_ids.push(ROLE_CTX);
    }
    seq_ids.push(CLAUSE);
    role_ids.push(ROLE_CTX);

    let mut bmes = Vec::with_capacity(cand_chars.len());
    for term in terms {
        let len = term.chars().count();
        if len == 1 {
            bmes.push(ROLE_S);
        } else if len == 2 {
            bmes.extend([ROLE_B, ROLE_E]);
        } else if len > 2 {
            bmes.push(ROLE_B);
            bmes.resize(bmes.len() + len - 2, ROLE_M);
            bmes.push(ROLE_E);
        }
    }
    bmes.truncate(cand_chars.len());
    while bmes.len() < cand_chars.len() {
        bmes.push(ROLE_S);
    }
    for (c, role) in cand_chars.into_iter().zip(bmes) {
        seq_ids.push(ids.get(&c).copied().unwrap_or(UNKNOWN));
        role_ids.push(role);
    }
    seq_ids.push(END);
    role_ids.push(ROLE_EOS);
    (seq_ids, role_ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_encoding_matches_bmes_word_roles_and_context_bounds() {
        let ids = HashMap::from([
            ('建', 5),
            ('好', 6),
            ('仓', 7),
            ('库', 8),
            ('间', 9),
            ('请', 10),
        ]);
        let ctx = context_han_tail("请!", MAX_PLAUSIBILITY_CONTEXT_CHARS);
        assert_eq!(ctx, vec!['请']);
        let terms_word = vec!["建好".to_owned(), "仓库".to_owned()];
        let (seq, roles) = encode_sequence(&ids, &ctx, "建好仓库", &terms_word);
        assert_eq!(seq, vec![BEGIN, 10, CLAUSE, 5, 6, 7, 8, END]);
        assert_eq!(
            roles,
            vec![
                ROLE_CTX, ROLE_CTX, ROLE_CTX, ROLE_B, ROLE_E, ROLE_B, ROLE_E, ROLE_EOS
            ]
        );

        let terms_frag = vec!["间".to_owned(), "好".to_owned(), "仓库".to_owned()];
        let (seq_f, roles_f) = encode_sequence(&ids, &[], "间好仓库", &terms_frag);
        assert_eq!(seq_f, vec![BEGIN, CLAUSE, 9, 6, 7, 8, END]);
        assert_eq!(
            roles_f,
            vec![ROLE_CTX, ROLE_CTX, ROLE_S, ROLE_S, ROLE_B, ROLE_E, ROLE_EOS]
        );
    }
}
