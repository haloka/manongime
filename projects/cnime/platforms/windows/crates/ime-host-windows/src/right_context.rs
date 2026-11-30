//! The document text right of the caret chooses among the complete rows (docs/139).
//!
//! Every other layer reads only what is left of the caret. When the user goes back into a
//! sentence and types in front of text that is already there (`jiekou` between 我整个 and 文档),
//! the text that follows is the strongest evidence for the word, and the engine never saw it: 借口
//! stayed first where only 接口 continues into 文档.
//!
//! This step runs last among the layers that choose the first. The shipped first and its best
//! complete challengers keep their decision-scale terms (the path's dictionary score, the language
//! and association evidence after the left context, and the neural score in the enhanced mode);
//! each also gets the log probability of the first Han characters right of the caret after the
//! left context and the row itself. The best challenger moves first when it leads the shipped
//! first by the rule's margin. Nothing else on the page changes.
//!
//! The rule abstains (the page stays as it was) when no Han character directly follows the caret,
//! when the first is not a complete Han dictionary path the models can judge, and in the enhanced
//! mode when the neural model cannot score the request. The caller keeps it away from sensitive
//! scopes, from rows an earlier layer locked, and from the user's own learned choices.
use std::collections::HashSet;
use std::io;

use crate::character_language::{RequestContinuationScorer, association_clause};
use crate::language_decision::{
    NeuralScorer, Parameters, Request, RightContext, han, representation_score,
};
use crate::product_candidates::ProductDecodeCandidate;

/// Han characters right of the caret that are scored: the simulation gained nothing from a fourth
/// and lost with one or two under unrelated right text.
pub(crate) const HEAD_CHARACTERS: usize = 3;
/// Rows compared: the first and its best challengers. Each row is scored twice by the neural
/// model (alone and continued into the right text), and one call holds this many texts.
const ROWS: usize = ime_model_ort::MAX_NEURAL_CANDIDATES / 2;

/// The Han characters directly right of the caret, at most [`HEAD_CHARACTERS`]. Anything else
/// first (a space, a mark, a letter) means the next word is not adjacent, and nothing is read.
pub(crate) fn head(document_right_context: &str) -> &str {
    let end = document_right_context
        .char_indices()
        .take(HEAD_CHARACTERS)
        .take_while(|(_, character)| han(*character))
        .last()
        .map_or(0, |(at, character)| at + character.len_utf8());
    &document_right_context[..end]
}

struct Row {
    /// Position in the candidate list.
    index: usize,
    lexical: f64,
    language: f64,
    association: f64,
    /// 4-gram log probability of the head after the left context and this row.
    right: f64,
    neural: f64,
    /// The same from the neural model.
    right_neural: f64,
}

impl Row {
    fn ngram(&self, parameters: &Parameters, rule: RightContext) -> f64 {
        self.lexical
            + parameters.language_weight * self.language
            + parameters.association_weight * self.association
            + rule.language_weight * self.right
    }

    fn value(&self, parameters: &Parameters, rule: RightContext) -> f64 {
        self.ngram(parameters, rule)
            + parameters.neural_weight * self.neural
            + rule.neural_weight * self.right_neural
    }
}

/// Distinct character prefixes of the texts: the nodes the neural scoring tree adds.
fn tree_nodes(texts: &[String]) -> usize {
    texts
        .iter()
        .flat_map(|text| {
            text.char_indices()
                .map(move |(at, character)| &text[..at + character.len_utf8()])
        })
        .collect::<HashSet<_>>()
        .len()
}

/// Move the complete row the right text supports first. `request.context` is everything left of
/// the rows: the editor context and the text a partial selection already converted. Returns
/// whether the first changed; `trace` receives one JSON object with every compared row.
pub(crate) fn promote(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    neural: Option<&dyn NeuralScorer>,
    parameters: &Parameters,
    document_right_context: &str,
    primary: &mut [ProductDecodeCandidate],
    trace: Option<&mut String>,
) -> io::Result<bool> {
    let Some(rule) = parameters.right_context else {
        return Ok(false);
    };
    let head = head(document_right_context);
    let full = request.raw_pinyin.len();
    if head.is_empty()
        || primary
            .first()
            .is_none_or(|first| first.consumed_input_bytes != full)
    {
        return Ok(false);
    }
    let clause = association_clause(request.context);
    let mut rows = Vec::<Row>::new();
    for (index, choice) in primary.iter().enumerate() {
        if choice.consumed_input_bytes != full {
            continue;
        }
        let text = choice.candidate.term.as_str();
        let Some(lexical) = representation_score(request, &choice.candidate)? else {
            if index == 0 {
                return Ok(false);
            }
            continue;
        };
        // Another segmentation of a text already listed: the text keeps its best dictionary score.
        if let Some(row) = rows
            .iter_mut()
            .find(|row| primary[row.index].candidate.term == text)
        {
            row.lexical = row.lexical.max(lexical);
            continue;
        }
        let language = scorer.score_after(request.context, text);
        let right = scorer.score_after(&format!("{}{text}", request.context), head);
        // The flag is about the head's own characters, the same after every row.
        if right.unknown_characters {
            return Ok(false);
        }
        if language.unknown_characters {
            if index == 0 {
                return Ok(false);
            }
            continue;
        }
        rows.push(Row {
            index,
            lexical,
            language: language.log_probability,
            association: scorer.association(text, &clause),
            right: right.log_probability,
            neural: 0.0,
            right_neural: 0.0,
        });
    }
    if rows.len() < 2 {
        return Ok(false);
    }
    rows[1..].sort_by(|left, right| {
        right
            .ngram(parameters, rule)
            .total_cmp(&left.ngram(parameters, rule))
            .then_with(|| left.index.cmp(&right.index))
    });
    rows.truncate(ROWS);
    if parameters.neural_weight > 0.0 || rule.neural_weight > 0.0 {
        let Some(model) = neural else {
            return Ok(false);
        };
        let text = |row: &Row| primary[row.index].candidate.term.as_str();
        let longest = ime_model_ort::MAX_NEURAL_CANDIDATE_CHARACTERS - head.chars().count();
        if text(&rows[0]).chars().count() > longest {
            return Ok(false);
        }
        rows.retain(|row| text(row).chars().count() <= longest);
        // The weakest challengers leave until the scoring tree fits the mode's edge budget.
        let extended = loop {
            if rows.len() < 2 {
                return Ok(false);
            }
            let extended = rows
                .iter()
                .map(|row| format!("{}{head}", text(row)))
                .collect::<Vec<_>>();
            if tree_nodes(&extended) <= parameters.neural_edge_budget {
                break extended;
            }
            rows.pop();
        };
        let texts = rows
            .iter()
            .map(text)
            .chain(extended.iter().map(String::as_str))
            .collect::<Vec<_>>();
        let Some(values) = model.score(request.context, &texts, parameters.neural_context_tokens)
        else {
            return Ok(false);
        };
        if values.len() != texts.len() || values.iter().any(|value| !value.is_finite()) {
            return Ok(false);
        }
        let count = rows.len();
        for (position, row) in rows.iter_mut().enumerate() {
            row.neural = values[position];
            row.right_neural = values[count + position] - values[position];
        }
    }
    let first_value = rows[0].value(parameters, rule);
    let promoted = rows[1..]
        .iter()
        .max_by(|left, right| {
            left.value(parameters, rule)
                .total_cmp(&right.value(parameters, rule))
                .then_with(|| right.index.cmp(&left.index))
        })
        .filter(|row| row.value(parameters, rule) - first_value >= rule.margin)
        .map(|row| row.index);
    if let Some(trace) = trace {
        *trace = serde_json::json!({
            "raw": request.raw_pinyin,
            "context": request.context,
            "head": head,
            "language_weight": rule.language_weight,
            "neural_weight": rule.neural_weight,
            "margin": rule.margin,
            "promoted": promoted.map(|index| primary[index].candidate.term.as_str()),
            "rows": rows.iter().map(|row| serde_json::json!({
                "text": primary[row.index].candidate.term,
                "rank": row.index,
                "lexical": row.lexical,
                "language": row.language,
                "association": row.association,
                "right": row.right,
                "neural": row.neural,
                "right_neural": row.right_neural,
                "value": row.value(parameters, rule),
            })).collect::<Vec<_>>(),
        })
        .to_string();
    }
    let Some(index) = promoted else {
        return Ok(false);
    };
    primary[..=index].rotate_right(1);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::character_language::CharacterLanguageModel;
    use crate::character_language::tests::{bigram_fixture, with_file};
    use crate::language_decision::DEFAULT_PARAMETERS;
    use ime_lexicon::{
        Candidate, CandidateScoreKind, DecodedLexicalCoverage, Lexicon, LexiconLayerRole,
        SourceEntry, stable_candidate_id,
    };

    const RAW: &str = "gongshi";

    fn lexicon() -> Lexicon {
        let entries = [
            ("公事", "gong shi", 21_000.0),
            ("公式", "gong shi", 20_000.0),
            ("工事", "gong shi", 9_000.0),
            ("公", "gong", 500_000.0),
        ]
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap()
    }

    fn row(term: &str, pinyin: &str, consumed_input_bytes: usize) -> ProductDecodeCandidate {
        ProductDecodeCandidate {
            candidate: Candidate {
                stable_id: stable_candidate_id(term, pinyin),
                lexical_coverage: DecodedLexicalCoverage {
                    covered_syllables: 0,
                    total_syllables: pinyin.split_ascii_whitespace().count(),
                },
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight: 0.0,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                terms: vec![term.to_owned()],
                term_pinyin: vec![pinyin.to_owned()],
            },
            consumed_input_bytes,
        }
    }

    /// 公事 is first; 公 is the prefix row that must stay where it is.
    fn page() -> Vec<ProductDecodeCandidate> {
        vec![
            row("公事", "gong shi", RAW.len()),
            row("公式", "gong shi", RAW.len()),
            row("工事", "gong shi", RAW.len()),
            row("公", "gong", 4),
        ]
    }

    fn texts(primary: &[ProductDecodeCandidate]) -> Vec<&str> {
        primary
            .iter()
            .map(|choice| choice.candidate.term.as_str())
            .collect()
    }

    const NGRAM: RightContext = RightContext {
        language_weight: 1.0,
        neural_weight: 0.0,
        margin: 5.0,
    };

    /// After 事 almost only 情 follows, after 式 often 化: 化 right of the caret supports 公式.
    fn run(
        rule: Option<RightContext>,
        neural: Option<&dyn NeuralScorer>,
        right: &str,
        primary: &mut [ProductDecodeCandidate],
    ) -> (bool, String) {
        let fixture = bigram_fixture("公事式工化简情", &[("事情", 0.999), ("式化", 0.6)]);
        let lexicon = lexicon();
        let mut trace = String::new();
        let promoted = with_file(&fixture, |file| {
            let model = CharacterLanguageModel::load(file).unwrap();
            let scorer = RequestContinuationScorer::new(&model);
            let request = Request {
                lexicon: &lexicon,
                raw_pinyin: RAW,
                context: "",
                exact_resolution: true,
                minimum_syllables: 0,
                product_limit: 9,
            };
            promote(
                &request,
                &scorer,
                neural,
                &Parameters {
                    right_context: rule,
                    ..DEFAULT_PARAMETERS
                },
                right,
                primary,
                Some(&mut trace),
            )
            .unwrap()
        });
        (promoted, trace)
    }

    #[test]
    fn head_is_the_han_run_directly_right_of_the_caret() {
        assert_eq!(head("文档，稍后"), "文档");
        assert_eq!(head("一二三四五"), "一二三");
        assert_eq!(head("化"), "化");
        assert_eq!(head("，文档"), "");
        assert_eq!(head(" 文档"), "");
        assert_eq!(head("PPT文档"), "");
        assert_eq!(head(""), "");
    }

    #[test]
    fn the_row_the_right_text_continues_moves_first() {
        let mut primary = page();
        let (promoted, trace) = run(Some(NGRAM), None, "化简情况", &mut primary);
        assert!(promoted, "{trace}");
        assert_eq!(texts(&primary), ["公式", "公事", "工事", "公"]);
        let trace: serde_json::Value = serde_json::from_str(&trace).unwrap();
        assert_eq!(trace["head"], "化简情");
        assert_eq!(trace["promoted"], "公式");
        assert_eq!(trace["rows"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn the_page_stays_without_adjacent_han_text_or_without_the_rule() {
        for (rule, right) in [
            (Some(NGRAM), ""),
            (Some(NGRAM), "，化简"),
            (Some(NGRAM), " 化简"),
            (None, "化简"),
        ] {
            let mut primary = page();
            let (promoted, trace) = run(rule, None, right, &mut primary);
            assert!(!promoted && trace.is_empty(), "{right}: {trace}");
            assert_eq!(primary, page());
        }
    }

    #[test]
    fn a_lead_below_the_margin_or_right_text_for_the_first_changes_nothing() {
        let mut primary = page();
        let rule = RightContext {
            margin: 64.0,
            ..NGRAM
        };
        let (promoted, trace) = run(Some(rule), None, "化简", &mut primary);
        assert!(!promoted && trace.contains("\"promoted\":null"), "{trace}");
        assert_eq!(primary, page());
        // 情 continues the first, so nothing leads it.
        let (promoted, _) = run(Some(NGRAM), None, "情", &mut primary);
        assert!(!promoted);
        assert_eq!(primary, page());
    }

    #[test]
    fn an_incomplete_first_or_one_outside_the_dictionary_is_left_alone() {
        let mut primary = page();
        primary.rotate_right(1);
        let before = primary.clone();
        assert!(!run(Some(NGRAM), None, "化简", &mut primary).0);
        assert_eq!(primary, before);
        let mut primary = page();
        primary[0] = row("攻势", "gong shi", RAW.len());
        let before = primary.clone();
        assert!(!run(Some(NGRAM), None, "化简", &mut primary).0);
        assert_eq!(primary, before);
    }

    /// Scores a row alone at -2 and its continuation into the head by the table.
    struct Continuation(Option<&'static [(&'static str, f64)]>);

    impl NeuralScorer for Continuation {
        fn score(&self, context: &str, candidates: &[&str], _tokens: usize) -> Option<Vec<f64>> {
            assert_eq!(context, "");
            let table = self.0?;
            Some(
                candidates
                    .iter()
                    .map(|text| {
                        table
                            .iter()
                            .find(|(row, _)| row == text)
                            .map_or(-2.0, |(_, value)| *value)
                    })
                    .collect(),
            )
        }
    }

    #[test]
    fn the_neural_continuation_decides_when_the_rule_weighs_it() {
        let rule = RightContext {
            language_weight: 0.0,
            neural_weight: 1.0,
            margin: 5.0,
        };
        let model = Continuation(Some(&[
            ("公事简", -14.0),
            ("公式简", -3.0),
            ("工事简", -9.0),
        ]));
        let mut primary = page();
        let (promoted, trace) = run(Some(rule), Some(&model), "简", &mut primary);
        assert!(promoted, "{trace}");
        assert_eq!(texts(&primary), ["公式", "公事", "工事", "公"]);
        let trace: serde_json::Value = serde_json::from_str(&trace).unwrap();
        assert_eq!(trace["rows"][0]["right_neural"], -12.0);
        // Without the model, or when it cannot score the request, the rule abstains.
        for model in [None, Some(&Continuation(None) as &dyn NeuralScorer)] {
            let mut primary = page();
            let (promoted, trace) = run(Some(rule), model, "简", &mut primary);
            assert!(!promoted && trace.is_empty(), "{trace}");
            assert_eq!(primary, page());
        }
    }
}
