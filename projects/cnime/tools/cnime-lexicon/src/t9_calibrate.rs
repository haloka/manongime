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

    let mut jsonl_files: Vec<std::path::PathBuf> = fs::read_dir(benchmarks_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .collect();
    jsonl_files.sort();
    for path in jsonl_files {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("cases.jsonl");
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
                path_raw_ends: &t9.path_raw_ends,
                locked_syllable_count: 0,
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
    let rule = ime_lexicon::standalone_table::DEFAULT_STANDALONE_TERMS;
    let reach = ime_lexicon::standalone_table::STANDALONE_REACH;
    let characters = ime_lexicon::standalone_table::characters(&rule);
    lexicon.set_standalone_extension(Some(ime_lexicon::StandaloneExtension {
        characters,
        reach,
        edges: rule.edges,
        results: rule.results,
    }));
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

#[derive(Default, Debug, Clone)]
struct StratifiedBucket {
    total: usize,
    k26_top1: usize,
    k26_top3: usize,
    k26_top10: usize,
    t9_reading_alive: usize,
    t9_top1: usize,
    t9_top3: usize,
    t9_top10: usize,
    t9_slot23_checked: usize,
    t9_slot23_fragmented: usize,
    t9_dangling_dup_cases: usize,
}

impl StratifiedBucket {
    fn to_json(&self) -> Value {
        let pct = |n: usize, d: usize| -> f64 {
            if d == 0 {
                0.0
            } else {
                (10000.0 * n as f64 / d as f64).round() / 100.0
            }
        };
        serde_json::json!({
            "total": self.total,
            "26key_top1_pct": pct(self.k26_top1, self.total),
            "26key_top3_pct": pct(self.k26_top3, self.total),
            "26key_top10_pct": pct(self.k26_top10, self.total),
            "t9_stage0_reading_survival_pct": pct(self.t9_reading_alive, self.total),
            "t9_top1_pct": pct(self.t9_top1, self.total),
            "t9_top3_pct": pct(self.t9_top3, self.total),
            "t9_top10_pct": pct(self.t9_top10, self.total),
            "t9_slot23_checked": self.t9_slot23_checked,
            "t9_slot23_fragmented_pct": pct(self.t9_slot23_fragmented, self.t9_slot23_checked),
            "t9_dangling_dup_cases": self.t9_dangling_dup_cases,
        })
    }
}

fn stratum_for_syllables(syls: usize) -> Option<&'static str> {
    match syls {
        2 => Some("2_syl"),
        3 => Some("3_syl"),
        4 => Some("4_syl"),
        5..=6 => Some("5_6_syl"),
        7..=8 => Some("7_8_syl"),
        9..=12 => Some("9_12_syl"),
        _ => None,
    }
}

fn is_han_char(ch: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&ch) || ('\u{4e00}'..='\u{9fff}').contains(&ch)
}

fn percentile_ms(sorted_us: &[u128], q_num: usize, q_den: usize) -> f64 {
    if sorted_us.is_empty() {
        return 0.0;
    }
    let idx = ((sorted_us.len() * q_num).div_ceil(q_den)).saturating_sub(1).min(sorted_us.len() - 1);
    (sorted_us[idx] as f64) / 1000.0
}

pub fn run_bench_t9_vs_26(
    model_path: &Path,
    lm_path: &Path,
    suites_dir: &Path,
    out_dir: &Path,
) -> io::Result<()> {
    let mut lexicon = Lexicon::open(model_path)?;
    let rule = ime_lexicon::standalone_table::DEFAULT_STANDALONE_TERMS;
    let reach = ime_lexicon::standalone_table::STANDALONE_REACH;
    let characters = ime_lexicon::standalone_table::characters(&rule);
    lexicon.set_standalone_extension(Some(ime_lexicon::StandaloneExtension {
        characters,
        reach,
        edges: rule.edges,
        results: rule.results,
    }));
    let lm = Arc::new(HybridLanguageModel::open(lm_path)?);
    lexicon.set_word_transition_model(Arc::clone(&lm) as Arc<dyn WordTransitionModel>);

    let suite_files = [
        "general-exact.jsonl",
        "chat-dev.jsonl",
        "live-sentences.jsonl",
        "user-regression.jsonl",
    ];

    struct StratCase {
        raw_pinyin: String,
        expected_reading: String,
        digits: String,
        context: String,
        target: String,
        syllables: usize,
        jianpin_digits: Option<(String, bool)>,
    }

    let mut cases = Vec::<StratCase>::new();
    for name in suite_files {
        let path = suites_dir.join(name);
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
            if raw_pinyin.is_empty()
                || !raw_pinyin.bytes().all(|b| b.is_ascii_lowercase())
                || target.is_empty()
                || !target.chars().all(is_han_char)
            {
                continue;
            }
            let target_len = target.chars().count();
            if stratum_for_syllables(target_len).is_none() {
                continue;
            }
            let Ok(seg_paths) = lexicon.segment(raw_pinyin, 4) else {
                continue;
            };
            let Some(syls) = seg_paths.into_iter().find(|p| p.len() == target_len) else {
                continue;
            };
            let Ok(digits) = pinyin_to_t9_continuous(raw_pinyin) else {
                continue;
            };
            let context = v
                .get("context")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let jianpin_digits = if (2..=4).contains(&target_len)
                && matches!(name, "general-exact.jsonl" | "chat-dev.jsonl")
            {
                let jp_raw: String = syls
                    .iter()
                    .map(|s| &s[..1])
                    .collect();
                let starts_zero_init = syls
                    .first()
                    .and_then(|s| s.as_bytes().first())
                    .is_some_and(|b| matches!(b, b'a' | b'e' | b'o'));
                pinyin_to_t9_continuous(&jp_raw)
                    .ok()
                    .map(|d| (d, starts_zero_init))
            } else {
                None
            };
            cases.push(StratCase {
                raw_pinyin: raw_pinyin.to_owned(),
                expected_reading: syls.join(" "),
                digits,
                context,
                target: target.to_owned(),
                syllables: target_len,
                jianpin_digits,
            });
        }
    }

    let strata_order = ["2_syl", "3_syl", "4_syl", "5_6_syl", "7_8_syl", "9_12_syl"];
    let mut buckets = std::collections::BTreeMap::<&'static str, StratifiedBucket>::new();
    for s in strata_order {
        buckets.insert(s, StratifiedBucket::default());
    }
    let mut overall = StratifiedBucket::default();
    let mut jp_all = BucketStats::default();
    let mut jp_zero_init = BucketStats::default();
    let mut lat_26_us = Vec::<u128>::with_capacity(cases.len());
    let mut lat_t9_us = Vec::<u128>::with_capacity(cases.len());
    let empty_personal = HashSet::new();
    let eng_weights = EngineWeights::default();

    for c in &cases {
        let Some(stratum_key) = stratum_for_syllables(c.syllables) else {
            continue;
        };

        // 1) 26-key baseline decode (same Lexicon + HybridLM, no neural).
        let mut dec26 = IncrementalDecoder::default();
        let t26 = Instant::now();
        let res26 = dec26.resolve_with_policy(
            &lexicon,
            &c.raw_pinyin,
            16,
            ime_lexicon::DEFAULT_BEAM_WIDTH,
            ime_lexicon::TolerancePolicy::disabled(),
        )?;
        let terms26: Vec<String> = if let Some(ref baseline) = res26 {
            let baseline_rows: Vec<_> = baseline
                .candidates
                .iter()
                .map(|cand| (cand.clone(), baseline.consumed_input_bytes))
                .collect();
            let ranked = ime_engine::rank_and_format(ime_engine::EngineRequest {
                lexicon: &lexicon,
                hybrid_lm: lm.as_ref(),
                neural: None,
                user_data: None,
                time_bucket: 0,
                personal_term_ids: &empty_personal,
                raw_pinyin: &c.raw_pinyin,
                context: &c.context,
                converted_prefix: "",
                document_right_context: "",
                baseline,
                recall_candidates: &baseline.candidates,
                baseline_rows: &baseline_rows,
                limit: 16,
                weights: eng_weights,
                locks_first: false,
                locks_homepage: false,
                association_scorer: None,
                explicit_literal_in_context: false,
                ephemeral_penalties: None,
                spoken_collocations: None,
            })?;
            ranked
                .into_iter()
                .filter(|(_, cons)| *cons == c.raw_pinyin.len())
                .map(|(cand, _)| cand.term)
                .collect()
        } else {
            Vec::new()
        };
        lat_26_us.push(t26.elapsed().as_micros());

        // 2) T9 decode.
        let mut dec_t9 = IncrementalDecoder::default();
        let tt9 = Instant::now();
        let t9 = dec_t9.resolve_t9(&lexicon, &[], &c.digits, 16, 16, T9Weights::default())?;
        let reading_alive = t9.path_penalties.contains_key(&c.expected_reading);
        let t9_full_rows: Vec<ime_lexicon::Candidate> = if let Some(ref baseline) = t9.resolution {
            let full_units = baseline.consumed_input_bytes;
            let baseline_rows: Vec<_> = baseline
                .candidates
                .iter()
                .map(|cand| (cand.clone(), full_units))
                .collect();
            let formatted = ime_engine::rank_t9_candidates(T9EngineRequest {
                lexicon: &lexicon,
                hybrid_lm: lm.as_ref(),
                neural: None,
                user_data: None,
                time_bucket: 0,
                personal_term_ids: &empty_personal,
                context: &c.context,
                converted_prefix: "",
                baseline,
                recall_candidates: &t9.recall_candidates,
                baseline_rows: &baseline_rows,
                prefix_rows: &t9.prefix_candidates,
                path_penalties: &t9.path_penalties,
                path_priors: &t9.path_priors,
                path_is_tail: &t9.path_is_tail,
                path_raw_ends: &t9.path_raw_ends,
                locked_syllable_count: 0,
                has_exact_paths: t9.has_exact_paths,
                full_consumed_units: full_units,
                limit: 16,
                weights: eng_weights,
                locks_first: false,
            })?;
            formatted
                .into_iter()
                .filter(|row| !row.is_tail_completion && row.consumed_units == full_units)
                .map(|row| row.candidate)
                .collect()
        } else {
            Vec::new()
        };
        lat_t9_us.push(tt9.elapsed().as_micros());

        let pos26 = terms26.iter().position(|t| t == &c.target);
        let post9 = t9_full_rows.iter().position(|cand| cand.term == c.target);

        let mut slot23_checked = 0_usize;
        let mut slot23_frag = 0_usize;
        if c.syllables >= 4 {
            for cand in t9_full_rows.iter().skip(1).take(2) {
                slot23_checked += 1;
                let is_whole = cand.terms.len() == 1 && cand.terms[0] == cand.term;
                if !is_whole && cand.lexical_coverage.covered_syllables < c.syllables {
                    slot23_frag += 1;
                }
            }
        }
        let mut dprefix_seen = HashSet::<String>::new();
        let mut has_dangling_dup = false;
        let is_modal_or_struct_tail = |ch: char| -> bool {
            matches!(
                ch,
                '了' | '吗'
                    | '呢'
                    | '吧'
                    | '啊'
                    | '呀'
                    | '哦'
                    | '嘛'
                    | '啦'
                    | '的'
                    | '地'
                    | '得'
                    | '着'
                    | '过'
                    | '们'
                    | '儿'
            )
        };
        for cand in &t9_full_rows {
            let is_whole = cand.terms.len() == 1 && cand.terms[0] == cand.term;
            if !is_whole
                && cand.terms.len() >= 2
                && cand.terms[..cand.terms.len() - 1]
                    .iter()
                    .any(|t| t.chars().count() >= 2)
                && cand.terms.last().is_some_and(|last| {
                    let mut cs = last.chars();
                    matches!((cs.next(), cs.next()), (Some(ch), None) if !is_modal_or_struct_tail(ch))
                })
            {
                let dp = cand.terms[..cand.terms.len() - 1].concat();
                if !dprefix_seen.insert(dp) {
                    has_dangling_dup = true;
                    break;
                }
            }
        }

        for b in [buckets.get_mut(stratum_key).unwrap(), &mut overall] {
            b.total += 1;
            if pos26 == Some(0) {
                b.k26_top1 += 1;
            }
            if pos26.is_some_and(|r| r < 3) {
                b.k26_top3 += 1;
            }
            if pos26.is_some_and(|r| r < 10) {
                b.k26_top10 += 1;
            }
            if reading_alive {
                b.t9_reading_alive += 1;
            }
            if post9 == Some(0) {
                b.t9_top1 += 1;
            }
            if post9.is_some_and(|r| r < 3) {
                b.t9_top3 += 1;
            }
            if post9.is_some_and(|r| r < 10) {
                b.t9_top10 += 1;
            }
            b.t9_slot23_checked += slot23_checked;
            b.t9_slot23_fragmented += slot23_frag;
            if has_dangling_dup {
                b.t9_dangling_dup_cases += 1;
            }
        }

        // 3) Optional jianpin recall probe (single-initial digits for 2..=4 syllables).
        if let Some((ref jp_digits, starts_zero_init)) = c.jianpin_digits {
            let mut dec_jp = IncrementalDecoder::default();
            let t9_jp = dec_jp.resolve_t9(&lexicon, &[], jp_digits, 16, 16, T9Weights::default())?;
            let jp_terms: Vec<String> = if let Some(ref baseline) = t9_jp.resolution {
                let full_units = baseline.consumed_input_bytes;
                let baseline_rows: Vec<_> = baseline
                    .candidates
                    .iter()
                    .map(|cand| (cand.clone(), full_units))
                    .collect();
                let formatted = rank_t9_and_format(T9EngineRequest {
                    lexicon: &lexicon,
                    hybrid_lm: lm.as_ref(),
                    neural: None,
                    user_data: None,
                    time_bucket: 0,
                    personal_term_ids: &empty_personal,
                    context: &c.context,
                    converted_prefix: "",
                    baseline,
                    recall_candidates: &t9_jp.recall_candidates,
                    baseline_rows: &baseline_rows,
                    prefix_rows: &t9_jp.prefix_candidates,
                    path_penalties: &t9_jp.path_penalties,
                    path_priors: &t9_jp.path_priors,
                    path_is_tail: &t9_jp.path_is_tail,
                    path_raw_ends: &t9_jp.path_raw_ends,
                    locked_syllable_count: 0,
                    has_exact_paths: t9_jp.has_exact_paths,
                    full_consumed_units: full_units,
                    limit: 16,
                    weights: eng_weights,
                    locks_first: false,
                })?;
                formatted.into_iter().map(|(cand, _)| cand.term).collect()
            } else {
                Vec::new()
            };
            let jp_pos = jp_terms.iter().position(|t| t == &c.target);
            jp_all.total += 1;
            if jp_pos == Some(0) {
                jp_all.top1 += 1;
            }
            if jp_pos.is_some_and(|r| r < 5) {
                jp_all.top5 += 1;
            }
            if jp_pos.is_some_and(|r| r < 16) {
                jp_all.top16 += 1;
            }
            if starts_zero_init {
                jp_zero_init.total += 1;
                if jp_pos == Some(0) {
                    jp_zero_init.top1 += 1;
                }
                if jp_pos.is_some_and(|r| r < 5) {
                    jp_zero_init.top5 += 1;
                }
                if jp_pos.is_some_and(|r| r < 16) {
                    jp_zero_init.top16 += 1;
                }
            }
        }
    }

    lat_26_us.sort_unstable();
    lat_t9_us.sort_unstable();
    let mut strata_json = serde_json::Map::new();
    for s in strata_order {
        strata_json.insert(s.to_owned(), buckets[s].to_json());
    }
    let pct = |n: usize, d: usize| -> f64 {
        if d == 0 {
            0.0
        } else {
            (10000.0 * n as f64 / d as f64).round() / 100.0
        }
    };
    let report = serde_json::json!({
        "schema": "cnime-t9-vs-26-stratified-v1",
        "model": model_path.display().to_string(),
        "lm": lm_path.display().to_string(),
        "total_cases": overall.total,
        "overall": overall.to_json(),
        "strata": strata_json,
        "jianpin": {
            "total": jp_all.total,
            "top1_pct": pct(jp_all.top1, jp_all.total),
            "top5_pct": pct(jp_all.top5, jp_all.total),
            "top16_pct": pct(jp_all.top16, jp_all.total),
            "zero_initial_total": jp_zero_init.total,
            "zero_initial_top5_pct": pct(jp_zero_init.top5, jp_zero_init.total),
            "zero_initial_top16_pct": pct(jp_zero_init.top16, jp_zero_init.total),
        },
        "latency_ms": {
            "26key_p50": percentile_ms(&lat_26_us, 50, 100),
            "26key_p95": percentile_ms(&lat_26_us, 95, 100),
            "t9_p50": percentile_ms(&lat_t9_us, 50, 100),
            "t9_p95": percentile_ms(&lat_t9_us, 95, 100),
        }
    });

    fs::create_dir_all(out_dir)?;
    let json_path = out_dir.join("t9-vs-26-stratified.json");
    fs::write(
        &json_path,
        serde_json::to_vec_pretty(&report).map_err(io::Error::other)?,
    )?;

    println!("=== 26-Key vs T9 Stratified Benchmark ({} cases) ===", overall.total);
    println!(
        "{:<10} {:>6} | {:>7} {:>7} | {:>7} {:>7} {:>7} {:>7} | {:>8} {:>6}",
        "Stratum", "N", "26-T1", "26-T3", "T9-S0%", "T9-T1", "T9-T3", "T9-T10", "#23Frag", "DngDup"
    );
    for (label, b) in strata_order
        .iter()
        .map(|&s| (s, &buckets[s]))
        .chain(std::iter::once(("OVERALL", &overall)))
    {
        println!(
            "{:<10} {:>6} | {:>6.2}% {:>6.2}% | {:>6.2}% {:>6.2}% {:>6.2}% {:>6.2}% | {:>7.2}% {:>6}",
            label,
            b.total,
            pct(b.k26_top1, b.total),
            pct(b.k26_top3, b.total),
            pct(b.t9_reading_alive, b.total),
            pct(b.t9_top1, b.total),
            pct(b.t9_top3, b.total),
            pct(b.t9_top10, b.total),
            pct(b.t9_slot23_fragmented, b.t9_slot23_checked),
            b.t9_dangling_dup_cases,
        );
    }
    println!(
        "Jianpin (N={}): Top-1={:.2}%, Top-5={:.2}%, Top-16={:.2}% | Zero-initial a/e/o (N={}): Top-5={:.2}%, Top-16={:.2}%",
        jp_all.total,
        pct(jp_all.top1, jp_all.total),
        pct(jp_all.top5, jp_all.total),
        pct(jp_all.top16, jp_all.total),
        jp_zero_init.total,
        pct(jp_zero_init.top5, jp_zero_init.total),
        pct(jp_zero_init.top16, jp_zero_init.total),
    );
    println!(
        "Latency: 26-key P50={:.2}ms P95={:.2}ms | T9 P50={:.2}ms P95={:.2}ms",
        percentile_ms(&lat_26_us, 50, 100),
        percentile_ms(&lat_26_us, 95, 100),
        percentile_ms(&lat_t9_us, 50, 100),
        percentile_ms(&lat_t9_us, 95, 100),
    );
    println!("Saved receipt: {}", json_path.display());
    Ok(())
}
