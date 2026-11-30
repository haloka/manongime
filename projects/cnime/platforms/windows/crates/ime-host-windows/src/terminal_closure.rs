//! Resolve a stranded homophone by a unique overlapping, fully lexical tail.
use super::{ProductDecodeCandidate, explicit_reference};
use crate::candidate_path::exact_primary_paths;
use ime_lexicon::{Candidate, CandidateResolution, Lexicon};
use std::{collections::HashMap, io};

fn stranded(c: &Candidate) -> bool {
    c.terms.len() == 2
        && c.terms[0].chars().count() >= 4
        && c.terms[1].chars().count() == 1
        && !"的地得是了着过吗呢吧啊呀么哦与和及或在中上下前后内外时日年月".contains(&c.terms[1])
        && (5..=12).contains(&c.term.chars().count())
        && !periodic(&c.terms[0])
}

fn periodic(text: &str) -> bool {
    let chars = text.chars().collect::<Vec<_>>();
    (1..=chars.len() / 2).any(|period| {
        chars
            .iter()
            .enumerate()
            .all(|(i, c)| *c == chars[i % period])
    })
}

fn shared_prefix(a: &str, b: &str) -> bool {
    let a = a.chars().collect::<Vec<_>>();
    let b = b.chars().collect::<Vec<_>>();
    a.len() == b.len() && a.len() >= 5 && a[..a.len() - 1] == b[..b.len() - 1]
}

pub(super) fn decide(
    lexicon: &Lexicon,
    choices: &mut Vec<ProductDecodeCandidate>,
    resolution: &CandidateResolution,
    raw: &str,
    context: &str,
    limit: usize,
) -> io::Result<Vec<String>> {
    let Some(base) = choices
        .first()
        .filter(|c| c.consumed_input_bytes == raw.len() && stranded(&c.candidate))
        .map(|c| c.candidate.clone())
    else {
        return Ok(Vec::new());
    };
    if explicit_reference(context, &base.term) {
        return Ok(Vec::new());
    }
    let mut supported = HashMap::<String, Candidate>::new();
    for path in exact_primary_paths(raw, &resolution.candidates) {
        if path.pinyin != base.pinyin
            || path.terms.len() != 2
            || !path.terms.iter().all(|w| w.chars().count() >= 2)
            || path.terms[0].chars().count() >= base.terms[0].chars().count()
            || !base.terms[0].starts_with(&path.terms[0])
            || !shared_prefix(&path.term, &base.term)
            || base.base_log_score() - path.base_log_score() > 5.0
        {
            continue;
        }
        if let Some(verified) = lexicon.compose_exact_path(&path.terms, &path.term_pinyin)?
            && base.base_log_score() - verified.base_log_score() <= 5.0
        {
            supported.entry(verified.term.clone()).or_insert(verified);
        }
    }
    // Multiple lexical completions are real ambiguity; never choose by a suffix table.
    if supported.len() != 1 {
        return Ok(Vec::new());
    }
    let winner = supported.into_values().next().unwrap();
    let rejected = choices
        .iter()
        .filter(|c| {
            c.consumed_input_bytes == raw.len()
                && c.candidate.term != winner.term
                && c.candidate.pinyin == winner.pinyin
                && stranded(&c.candidate)
                && shared_prefix(&c.candidate.term, &winner.term)
                && !explicit_reference(context, &c.candidate.term)
        })
        .map(|c| c.candidate.term.clone())
        .collect::<Vec<_>>();
    if let Some(i) = choices
        .iter()
        .position(|c| c.consumed_input_bytes == raw.len() && c.candidate.term == winner.term)
    {
        choices.remove(i);
    } else if choices.len() >= limit {
        // Reclaim a proved-invalid whole first; never evict an unrelated complete reading.
        if let Some(i) = choices
            .iter()
            .position(|c| rejected.contains(&c.candidate.term))
        {
            choices.remove(i);
        } else {
            return Ok(Vec::new());
        }
    }
    choices.insert(
        0,
        ProductDecodeCandidate {
            candidate: winner,
            consumed_input_bytes: raw.len(),
        },
    );
    Ok(rejected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_lexicon::{CandidateResolutionKind, SourceEntry};
    #[test]
    fn overlapping_tail_uses_its_own_path_and_abstains_on_ambiguity_and_quotation() {
        let entries = [
            ("湖东三角", "hu dong san jiao"),
            ("湖东", "hu dong"),
            ("三角洲", "san jiao zhou"),
            ("三角州", "san jiao zhou"),
            ("周", "zhou"),
            ("州", "zhou"),
            ("的", "de"),
        ]
        .map(|(w, p)| SourceEntry {
            term: w.into(),
            pinyin: p.into(),
            weight: 1000.0,
        });
        let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let make = |terms: &[&str], readings: &[&str]| {
            lexicon
                .compose_exact_path(
                    &terms.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
                    &readings.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
                )
                .unwrap()
                .unwrap()
        };
        let bad = make(&["湖东三角", "周"], &["hu dong san jiao", "zhou"]);
        let good = make(&["湖东", "三角洲"], &["hu dong", "san jiao zhou"]);
        let raw = "hudongsanjiaozhou";
        let original = vec![ProductDecodeCandidate {
            candidate: bad.clone(),
            consumed_input_bytes: raw.len(),
        }];
        let mut resolution = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            candidates: vec![bad.clone(), good.clone()],
            consumed_input_bytes: raw.len(),
            correction: None,
            correction_count: 0,
            correction_cost: 0,
        };
        let mut choices = original.clone();
        assert_eq!(
            decide(&lexicon, &mut choices, &resolution, raw, "", 64).unwrap(),
            [bad.term.clone()]
        );
        assert_eq!(choices[0].candidate, good);
        let mut quoted = original.clone();
        assert!(
            decide(
                &lexicon,
                &mut quoted,
                &resolution,
                raw,
                "照录“湖东三角周”",
                64
            )
            .unwrap()
            .is_empty()
        );
        assert_eq!(quoted, original);
        resolution
            .candidates
            .push(make(&["湖东", "三角州"], &["hu dong", "san jiao zhou"]));
        assert!(
            decide(&lexicon, &mut quoted, &resolution, raw, "", 64)
                .unwrap()
                .is_empty()
        );
        assert_eq!(quoted, original);
        resolution.candidates.truncate(1);
        assert!(
            decide(&lexicon, &mut quoted, &resolution, raw, "", 64)
                .unwrap()
                .is_empty()
        );
        let particle = make(&["湖东三角", "的"], &["hu dong san jiao", "de"]);
        assert!(!stranded(&particle));
        assert!(periodic("哈哈哈哈哈"));
        assert!(periodic("呼啦呼啦"));
        assert!(!periodic("湖东三角"));
    }
}
