use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use ime_engine::{EngineWeights, T9EngineRequest, rank_t9_and_format};
use ime_lexicon::hybrid_lm::HybridLanguageModel;
use ime_lexicon::{IncrementalDecoder, Lexicon, T9Weights, WordTransitionModel, pinyin_to_t9_continuous};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaseBucket {
    ExactKq,
    Sentence,
    TailPrefix,
    Jianpin,
}

#[derive(Clone, Debug)]
struct T9EvalCase {
    case_id: String,
    bucket: CaseBucket,
    digits: String,
    context: String,
    target: String,
}

#[derive(Default, Debug)]
struct BucketStats {
    total: usize,
    top1: usize,
    top5: usize,
    top16: usize,
}

impl BucketStats {
    fn score(&self) -> f64 {
        if self.total == 0 {
            return 0.0;
        }
        (self.top1 as f64 + 0.5 * self.top5 as f64) / (self.total as f64)
    }
}

fn load_t9_eval_cases(lexicon: &Lexicon, benchmarks_dir: &Path) -> io::Result<Vec<T9EvalCase>> {
    let mut cases = Vec::new();
    let kq_path = benchmarks_dir.join("data").join("keystroke-quality-v1.tsv");
    let kq_text = fs::read_to_string(&kq_path)?;
    for line in kq_text.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 6 {
            continue;
        }
        let case_id = cols[0];
        let mode = cols[3];
        if mode != "exact" {
            continue;
        }
        let raw_pinyin: String = cols[4]
            .split('|')
            .filter(|tok| !tok.starts_with('<'))
            .collect::<Vec<_>>()
            .concat();
        let target = cols[5].trim();
        let Ok(digits) = pinyin_to_t9_continuous(&raw_pinyin) else {
            continue;
        };
        cases.push(T9EvalCase {
            case_id: case_id.to_owned(),
            bucket: CaseBucket::ExactKq,
            digits: digits.clone(),
            context: String::new(),
            target: target.to_owned(),
        });

        // Derive unfinished-tail case (drop last letter when >= 4 letters).
        if raw_pinyin.len() >= 4 {
            let prefix_raw = &raw_pinyin[..raw_pinyin.len() - 1];
            if let Ok(tail_digits) = pinyin_to_t9_continuous(prefix_raw) {
                cases.push(T9EvalCase {
                    case_id: format!("{case_id}-tail"),
                    bucket: CaseBucket::TailPrefix,
                    digits: tail_digits,
                    context: String::new(),
                    target: target.to_owned(),
                });
            }
        }

        // Derive Jianpin case for 2..=4 syllables (digraph zh/ch/sh or single initial).
        if let Ok(seg_paths) = lexicon.segment(&raw_pinyin, 1) {
            if let Some(syls) = seg_paths.first() {
                if (2..=4).contains(&syls.len()) {
                    let jianpin_raw: String = syls
                        .iter()
                        .map(|s| {
                            if s.starts_with("zh") || s.starts_with("ch") || s.starts_with("sh") {
                                &s[..2]
                            } else {
                                &s[..1]
                            }
                        })
                        .collect();
                    if let Ok(jp_digits) = pinyin_to_t9_continuous(&jianpin_raw) {
                        cases.push(T9EvalCase {
                            case_id: format!("{case_id}-jp"),
                            bucket: CaseBucket::Jianpin,
                            digits: jp_digits,
                            context: String::new(),
                            target: target.to_owned(),
                        });
                    }
                }
            }
        }
    }

    for name in [
        "primary-language-guards-20261001.jsonl",
        "primary-path-guards-20260930.jsonl",
        "reported-candidates-20261006.jsonl",
        "reported-candidates-20261007.jsonl",
        "reported-candidates-20261008.jsonl",
    ] {
        let path = benchmarks_dir.join(name);
        if !path.is_file() {
            continue;
        }
        let body = fs::read_to_string(&path)?;
        for line in body.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let Some(raw_pinyin) = v.get("raw_pinyin").and_then(Value::as_str) else {
                continue;
            };
            let Some(target) = v.get("target").and_then(Value::as_str) else {
                continue;
            };
            let context = v
                .get("context")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let case_id = v
                .get("case_id")
                .and_then(Value::as_str)
                .unwrap_or(name)
                .to_owned();
            if let Ok(digits) = pinyin_to_t9_continuous(raw_pinyin) {
                cases.push(T9EvalCase {
                    case_id,
                    bucket: CaseBucket::Sentence,
                    digits,
                    context,
                    target: target.to_owned(),
                });
            }
        }
    }
    Ok(cases)
}

#[derive(Default)]
struct EvalSummary {
    exact_kq: BucketStats,
    sentence: BucketStats,
    tail_prefix: BucketStats,
    jianpin: BucketStats,
    latencies_us: Vec<u128>,
    exact_kq_misses: Vec<String>,
}

impl EvalSummary {
    fn weighted_objective(&self) -> f64 {
        0.50 * self.exact_kq.score()
            + 0.25 * self.sentence.score()
            + 0.15 * self.tail_prefix.score()
            + 0.10 * self.jianpin.score()
    }
}

fn evaluate_weights(
    lexicon: &Lexicon,
    lm: &HybridLanguageModel,
    cases: &[T9EvalCase],
    weights: T9Weights,
    record_latencies: bool,
) -> io::Result<EvalSummary> {
    let mut summary = EvalSummary::default();
    let empty_personal = HashSet::new();
    let eng_weights = EngineWeights::default();

    for case in cases {
        let mut decoder = IncrementalDecoder::default();
        let started = Instant::now();
        let t9 = decoder.resolve_t9(lexicon, &[], &case.digits, 16, 16, weights)?;
        let ranked_terms: Vec<String> = if let Some(ref baseline) = t9.resolution {
            let baseline_rows: Vec<_> = baseline
                .candidates
                .iter()
                .map(|c| (c.clone(), baseline.consumed_input_bytes))
                .collect();
            let formatted = rank_t9_and_format(T9EngineRequest {
                lexicon,
                hybrid_lm: lm,
                neural: None,
                user_data: None,
                time_bucket: 0,
                personal_term_ids: &empty_personal,
                context: &case.context,
                converted_prefix: "",
                baseline,
                recall_candidates: &t9.recall_candidates,
                baseline_rows: &baseline_rows,
                prefix_rows: &t9.prefix_candidates,
                path_penalties: &t9.path_penalties,
                path_priors: &t9.path_priors,
                path_is_tail: &t9.path_is_tail,
                has_exact_paths: t9.has_exact_paths,
                full_consumed_units: baseline.consumed_input_bytes,
                limit: 16,
                weights: eng_weights,
                locks_first: false,
            })?;
            formatted.into_iter().map(|(c, _)| c.term).collect()
        } else {
            Vec::new()
        };
        if record_latencies {
            summary.latencies_us.push(started.elapsed().as_micros());
        }

        let pos = ranked_terms.iter().position(|t| t == &case.target);
        let stats = match case.bucket {
            CaseBucket::ExactKq => &mut summary.exact_kq,
            CaseBucket::Sentence => &mut summary.sentence,
            CaseBucket::TailPrefix => &mut summary.tail_prefix,
            CaseBucket::Jianpin => &mut summary.jianpin,
        };
        stats.total += 1;
        if let Some(rank) = pos {
            if rank == 0 {
                stats.top1 += 1;
            }
            if rank < 5 {
                stats.top5 += 1;
            }
            if rank < 16 {
                stats.top16 += 1;
            }
        }
        if record_latencies && case.bucket == CaseBucket::ExactKq && pos.is_none_or(|r| r >= 5) {
            summary.exact_kq_misses.push(format!(
                "{}({} -> {}, got {:?})",
                case.case_id,
                case.digits,
                case.target,
                ranked_terms.iter().take(5).collect::<Vec<_>>()
            ));
        }
    }
    Ok(summary)
}

pub fn run_calibrate_t9(
    model_path: &Path,
    lm_path: &Path,
    benchmarks_dir: &Path,
) -> io::Result<()> {
    let mut lexicon = Lexicon::open(model_path)?;
    let lm = Arc::new(HybridLanguageModel::open(lm_path)?);
    lexicon.set_word_transition_model(Arc::clone(&lm) as Arc<dyn WordTransitionModel>);
    let cases = load_t9_eval_cases(&lexicon, benchmarks_dir)?;
    println!(
        "Loaded {} T9 eval cases from {} (T9Trie heap={} bytes)",
        cases.len(),
        benchmarks_dir.display(),
        lexicon.pinyin_table().t9().heap_bytes()
    );

    let mut best_obj = f64::NEG_INFINITY;
    let mut best_weights = T9Weights::default();

    for &w_bi_init in &[0.8_f32, 1.4, 2.0] {
        for &w_single_init in &[1.4_f32, 2.0, 2.6] {
            for &w_tail_prefix in &[2.0_f32, 2.8, 3.6, 4.5] {
                for &w_prior_scale in &[0.4_f32, 0.8, 1.2] {
                    let candidate_w = T9Weights {
                        w_full: 0.0,
                        w_bi_init,
                        w_single_init,
                        w_tail_prefix,
                        w_prior_scale,
                    };
                    let s = evaluate_weights(&lexicon, &lm, &cases, candidate_w, false)?;
                    let obj = s.weighted_objective();
                    if obj > best_obj {
                        best_obj = obj;
                        best_weights = candidate_w;
                        println!(
                            "new best obj={:.4} weights={:?} | kq=({}/{}, Top5 {}/{}) sent=({}/{}, Top5 {}/{}) tail=({}/{}, Top5 {}/{}) jp=(Top5 {}/{})",
                            obj,
                            best_weights,
                            s.exact_kq.top1,
                            s.exact_kq.total,
                            s.exact_kq.top5,
                            s.exact_kq.total,
                            s.sentence.top1,
                            s.sentence.total,
                            s.sentence.top5,
                            s.sentence.total,
                            s.tail_prefix.top1,
                            s.tail_prefix.total,
                            s.tail_prefix.top5,
                            s.tail_prefix.total,
                            s.jianpin.top5,
                            s.jianpin.total
                        );
                    }
                }
            }
        }
    }

    let final_eval = evaluate_weights(&lexicon, &lm, &cases, best_weights, true)?;
    let mut lats = final_eval.latencies_us.clone();
    lats.sort_unstable();
    let p50_ms = lats.get(lats.len() / 2).copied().unwrap_or(0) as f64 / 1000.0;
    let p95_ms = lats
        .get((lats.len() * 95) / 100)
        .copied()
        .unwrap_or(0) as f64
        / 1000.0;

    let kq_top1_pct = 100.0 * final_eval.exact_kq.top1 as f64 / final_eval.exact_kq.total.max(1) as f64;
    let kq_top5_pct = 100.0 * final_eval.exact_kq.top5 as f64 / final_eval.exact_kq.total.max(1) as f64;
    println!("\n=== BEST CALIBRATED T9 WEIGHTS ===");
    println!("{best_weights:?}");
    println!(
        "Exact KQ: Top-1={}/{} ({:.1}%), Top-5={}/{} ({:.1}%), Top-16={}/{}",
        final_eval.exact_kq.top1,
        final_eval.exact_kq.total,
        kq_top1_pct,
        final_eval.exact_kq.top5,
        final_eval.exact_kq.total,
        kq_top5_pct,
        final_eval.exact_kq.top16,
        final_eval.exact_kq.total
    );
    println!(
        "Sentences: Top-1={}/{}, Top-5={}/{}, Top-16={}/{}",
        final_eval.sentence.top1,
        final_eval.sentence.total,
        final_eval.sentence.top5,
        final_eval.sentence.total,
        final_eval.sentence.top16,
        final_eval.sentence.total
    );
    println!(
        "Tail prefix: Top-1={}/{}, Top-5={}/{}",
        final_eval.tail_prefix.top1,
        final_eval.tail_prefix.total,
        final_eval.tail_prefix.top5,
        final_eval.tail_prefix.total
    );
    println!(
        "Jianpin: Top-1={}/{}, Top-5={}/{}",
        final_eval.jianpin.top1,
        final_eval.jianpin.total,
        final_eval.jianpin.top5,
        final_eval.jianpin.total
    );
    println!("Latency (release single-pass): P50={p50_ms:.2} ms, P95={p95_ms:.2} ms");
    if !final_eval.exact_kq_misses.is_empty() {
        println!("Exact KQ misses outside Top-5: {:?}", final_eval.exact_kq_misses);
    }
    Ok(())
}
