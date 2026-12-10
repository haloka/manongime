use crate::binary::{SentenceReader, VERSION, read_u32, read_u64, write_u32, write_u64};
use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Instant;

const UNIGRAM_MAGIC: &[u8; 8] = b"CNIMKU1\0";
const BIGRAM_MAGIC: &[u8; 8] = b"CNIMKB1\0";
const TRIGRAM_MAGIC: &[u8; 8] = b"CNIMKT1\0";
const ID_BITS: u32 = 21;
const ID_MASK: u64 = (1_u64 << ID_BITS) - 1;

#[derive(Clone, Copy, Debug)]
struct Counted {
    key: u64,
    count: u32,
}

#[derive(Clone, Copy, Debug)]
struct Discount {
    one: f64,
    two: f64,
    three_plus: f64,
    n1: u64,
    n2: u64,
    n3: u64,
    n4: u64,
}

impl Discount {
    fn for_count(self, count: u32) -> f64 {
        match count {
            0 => 0.0,
            1 => self.one,
            2 => self.two,
            _ => self.three_plus,
        }
    }

    fn removed_mass(self, one: u32, two: u32, three_plus: u32) -> f64 {
        self.one * one as f64 + self.two * two as f64 + self.three_plus * three_plus as f64
    }
}

#[derive(Clone, Copy, Debug)]
struct Successor {
    token: u32,
    probability: f32,
}

#[derive(Debug)]
struct BigramRecord {
    context: u32,
    backoff: f32,
    successors: Vec<Successor>,
}

#[derive(Debug)]
struct TrigramRecord {
    first: u32,
    second: u32,
    backoff: f32,
    successors: Vec<Successor>,
}

#[derive(Debug)]
struct Model {
    unigrams: Vec<f32>,
    unigram_top: Vec<u32>,
    bigrams: Vec<BigramRecord>,
    trigrams: Vec<TrigramRecord>,
}

pub fn train(
    encoded: &Path,
    vocab: &Path,
    output: &Path,
    bigram_threshold: u32,
    trigram_threshold: u32,
    top_k: usize,
) -> io::Result<()> {
    if bigram_threshold == 0 || trigram_threshold == 0 || !(1..=64).contains(&top_k) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "thresholds must be positive and top-k must be 1..=64",
        ));
    }
    let vocabulary_size = read_vocabulary_size(vocab)?;
    if vocabulary_size >= (1_usize << ID_BITS) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "MKN vocabulary exceeds 21-bit token ID limit",
        ));
    }
    if output.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("immutable MKN output already exists: {}", output.display()),
        ));
    }
    fs::create_dir_all(output)?;
    fs::copy(vocab, output.join("vocab.tsv"))?;
    let started = Instant::now();

    eprintln!("MKN: collecting and sorting raw bigrams");
    let bigram_started = Instant::now();
    let mut bigram_keys = collect_keys(encoded, 2)?;
    bigram_keys.sort_unstable();
    let raw_bigrams = compress_counts(&bigram_keys);
    let unique_bigrams = raw_bigrams.len();
    let observed_bigrams = bigram_keys.len() as u64;
    drop(bigram_keys);
    let unigram_probabilities = continuation_unigrams(&raw_bigrams, vocabulary_size);
    let unigram_top = top_unigrams(&unigram_probabilities, top_k);
    write_unigrams(
        &output.join("mkn-unigrams.bin"),
        &unigram_probabilities,
        &unigram_top,
    )?;
    eprintln!(
        "MKN: {} unique bigrams in {:.3}s",
        unique_bigrams,
        bigram_started.elapsed().as_secs_f64()
    );
    drop(raw_bigrams);

    eprintln!("MKN: collecting and sorting raw trigrams");
    let trigram_started = Instant::now();
    let mut trigram_keys = collect_keys(encoded, 3)?;
    trigram_keys.sort_unstable();
    let observed_trigrams = trigram_keys.len() as u64;
    let (trigram_discount, unique_trigrams) = discount_from_sorted_keys(&trigram_keys);
    let mut continuation_keys = Vec::with_capacity(unique_trigrams);
    let mut previous = None;
    for key in &trigram_keys {
        if previous == Some(*key) {
            continue;
        }
        previous = Some(*key);
        let (_, second, successor) = unpack_trigram(*key);
        continuation_keys.push(pack_bigram(second, successor));
    }
    continuation_keys.sort_unstable();
    let continuation_bigrams = compress_counts(&continuation_keys);
    drop(continuation_keys);
    let bigram_discount = discount_from_counts(&continuation_bigrams);
    eprintln!(
        "MKN: {} unique trigrams in {:.3}s",
        unique_trigrams,
        trigram_started.elapsed().as_secs_f64()
    );

    let bigram_records = build_bigrams(
        &continuation_bigrams,
        &unigram_probabilities,
        bigram_discount,
        bigram_threshold,
        top_k,
    );
    write_bigrams(&output.join("mkn-bigrams.bin"), top_k, &bigram_records)?;
    drop(continuation_bigrams);

    let (trigram_contexts, trigram_successors) = write_trigrams(
        &output.join("mkn-trigrams.bin"),
        top_k,
        &trigram_keys,
        &bigram_records,
        &unigram_probabilities,
        trigram_discount,
        trigram_threshold,
    )?;
    drop(trigram_keys);

    let runtime_files = [
        "mkn-unigrams.bin",
        "mkn-bigrams.bin",
        "mkn-trigrams.bin",
        "vocab.tsv",
    ];
    let runtime_bytes = runtime_files.iter().try_fold(0_u64, |total, name| {
        Ok::<u64, io::Error>(total + fs::metadata(output.join(name))?.len())
    })?;
    let elapsed = started.elapsed().as_secs_f64();
    let mut report = BufWriter::new(File::create(output.join("model.json"))?);
    writeln!(report, "{{")?;
    writeln!(report, "  \"schema_version\": 1,")?;
    writeln!(
        report,
        "  \"model_type\": \"interpolated-modified-kneser-ney\","
    )?;
    writeln!(report, "  \"order\": 3,")?;
    writeln!(report, "  \"vocabulary_size\": {vocabulary_size},")?;
    writeln!(report, "  \"top_k\": {top_k},")?;
    writeln!(
        report,
        "  \"thresholds\": {{\"bigram\": {bigram_threshold}, \"trigram\": {trigram_threshold}}},"
    )?;
    write_discount_json(&mut report, "bigram", bigram_discount, true)?;
    write_discount_json(&mut report, "trigram", trigram_discount, true)?;
    writeln!(report, "  \"observed_bigrams\": {observed_bigrams},")?;
    writeln!(report, "  \"unique_bigrams\": {unique_bigrams},")?;
    writeln!(report, "  \"observed_trigrams\": {observed_trigrams},")?;
    writeln!(report, "  \"unique_trigrams\": {unique_trigrams},")?;
    writeln!(report, "  \"bigram_contexts\": {},", bigram_records.len())?;
    writeln!(
        report,
        "  \"bigram_successors\": {},",
        bigram_records
            .iter()
            .map(|record| record.successors.len() as u64)
            .sum::<u64>()
    )?;
    writeln!(report, "  \"trigram_contexts\": {trigram_contexts},")?;
    writeln!(report, "  \"trigram_successors\": {trigram_successors},")?;
    writeln!(report, "  \"runtime_bytes\": {runtime_bytes},")?;
    writeln!(report, "  \"training_seconds\": {elapsed:.3}")?;
    writeln!(report, "}}")?;
    report.flush()?;
    println!("trained exact pruned MKN 3-gram contexts={trigram_contexts} bytes={runtime_bytes}");
    Ok(())
}

pub fn evaluate(model_path: &Path, encoded: &Path, output: &Path) -> io::Result<()> {
    let load_started = Instant::now();
    let model = read_model(model_path)?;
    let load_ms = load_started.elapsed().as_secs_f64() * 1000.0;
    let mut reader = SentenceReader::open(encoded)?;
    let mut cases = 0_u64;
    let mut top1 = 0_u64;
    let mut top3 = 0_u64;
    let mut reciprocal_rank = 0.0_f64;
    while let Some(sentence) = reader.next_sentence()? {
        for position in 1..sentence.len() {
            let expected = sentence[position];
            if expected <= 2 {
                continue;
            }
            cases += 1;
            let first = position
                .checked_sub(2)
                .and_then(|index| sentence.get(index))
                .copied();
            let second = sentence.get(position - 1).copied();
            let predictions = model.predict(first, second, 3);
            if let Some(rank) = predictions.iter().position(|token| *token == expected) {
                if rank == 0 {
                    top1 += 1;
                }
                top3 += 1;
                reciprocal_rank += 1.0 / (rank + 1) as f64;
            }
        }
    }
    let denominator = cases.max(1) as f64;
    let mut writer = BufWriter::new(File::create(output)?);
    writeln!(writer, "{{")?;
    writeln!(writer, "  \"schema_version\": 1,")?;
    writeln!(
        writer,
        "  \"model_type\": \"interpolated-modified-kneser-ney\","
    )?;
    writeln!(writer, "  \"cases\": {cases},")?;
    writeln!(writer, "  \"coverage\": 1.0,")?;
    writeln!(
        writer,
        "  \"recall_at_1\": {:.8},",
        top1 as f64 / denominator
    )?;
    writeln!(
        writer,
        "  \"recall_at_3\": {:.8},",
        top3 as f64 / denominator
    )?;
    writeln!(
        writer,
        "  \"mrr_at_3\": {:.8},",
        reciprocal_rank / denominator
    )?;
    writeln!(writer, "  \"model_load_ms\": {load_ms:.3}")?;
    writeln!(writer, "}}")?;
    writer.flush()?;
    println!(
        "MKN cases={cases} recall@1={:.2}% recall@3={:.2}% mrr@3={:.4}",
        top1 as f64 * 100.0 / denominator,
        top3 as f64 * 100.0 / denominator,
        reciprocal_rank / denominator
    );
    Ok(())
}

pub fn audit(model_path: &Path, output: &Path) -> io::Result<()> {
    let model = read_model(model_path)?;
    let unigram_sum = model
        .unigrams
        .iter()
        .map(|value| *value as f64)
        .sum::<f64>();
    let mut maximum_bigram_error = 0.0_f64;
    let mut maximum_trigram_error = 0.0_f64;
    let mut invalid_values = 0_u64;
    let mut duplicate_successors = 0_u64;
    for record in &model.bigrams {
        invalid_values += invalid_record(record.backoff, &record.successors);
        duplicate_successors += duplicate_count(&record.successors);
        let kept = record
            .successors
            .iter()
            .map(|successor| successor.probability as f64)
            .sum::<f64>();
        let lower_kept = record
            .successors
            .iter()
            .map(|successor| model.unigram_probability(successor.token))
            .sum::<f64>();
        let total = kept + record.backoff as f64 * (unigram_sum - lower_kept);
        maximum_bigram_error = maximum_bigram_error.max((1.0 - total).abs());
    }
    for record in &model.trigrams {
        invalid_values += invalid_record(record.backoff, &record.successors);
        duplicate_successors += duplicate_count(&record.successors);
        let kept = record
            .successors
            .iter()
            .map(|successor| successor.probability as f64)
            .sum::<f64>();
        let lower_kept = record
            .successors
            .iter()
            .map(|successor| model.bigram_probability(record.second, successor.token))
            .sum::<f64>();
        let total = kept + record.backoff as f64 * (1.0 - lower_kept);
        maximum_trigram_error = maximum_trigram_error.max((1.0 - total).abs());
    }
    let bigrams_sorted = model
        .bigrams
        .windows(2)
        .all(|window| window[0].context < window[1].context);
    let trigrams_sorted = model
        .trigrams
        .windows(2)
        .all(|window| (window[0].first, window[0].second) < (window[1].first, window[1].second));
    let passed = (1.0 - unigram_sum).abs() <= 1e-5
        && maximum_bigram_error <= 1e-5
        && maximum_trigram_error <= 1e-5
        && invalid_values == 0
        && duplicate_successors == 0
        && bigrams_sorted
        && trigrams_sorted;
    let mut writer = BufWriter::new(File::create(output)?);
    writeln!(writer, "{{")?;
    writeln!(writer, "  \"schema_version\": 1,")?;
    writeln!(writer, "  \"audit\": \"cnime-mkn-probability-v1\",")?;
    writeln!(writer, "  \"passed\": {passed},")?;
    writeln!(writer, "  \"unigram_sum\": {unigram_sum:.10},")?;
    writeln!(
        writer,
        "  \"maximum_bigram_normalization_error\": {maximum_bigram_error:.10},"
    )?;
    writeln!(
        writer,
        "  \"maximum_trigram_normalization_error\": {maximum_trigram_error:.10},"
    )?;
    writeln!(writer, "  \"invalid_values\": {invalid_values},")?;
    writeln!(
        writer,
        "  \"duplicate_successors\": {duplicate_successors},"
    )?;
    writeln!(writer, "  \"bigram_contexts_sorted\": {bigrams_sorted},")?;
    writeln!(writer, "  \"trigram_contexts_sorted\": {trigrams_sorted}")?;
    writeln!(writer, "}}")?;
    writer.flush()?;
    if passed {
        println!(
            "MKN audit passed bigram_error={maximum_bigram_error:.3e} trigram_error={maximum_trigram_error:.3e}"
        );
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "MKN probability audit failed",
        ))
    }
}

fn invalid_record(backoff: f32, successors: &[Successor]) -> u64 {
    u64::from(!backoff.is_finite() || backoff < 0.0)
        + successors
            .iter()
            .filter(|successor| !successor.probability.is_finite() || successor.probability < 0.0)
            .count() as u64
}

fn duplicate_count(successors: &[Successor]) -> u64 {
    let mut tokens: Vec<u32> = successors.iter().map(|successor| successor.token).collect();
    tokens.sort_unstable();
    tokens
        .windows(2)
        .filter(|window| window[0] == window[1])
        .count() as u64
}

impl Model {
    fn unigram_probability(&self, token: u32) -> f64 {
        self.unigrams.get(token as usize).copied().unwrap_or(0.0) as f64
    }

    fn bigram_probability(&self, context: u32, token: u32) -> f64 {
        let Ok(index) = self
            .bigrams
            .binary_search_by_key(&context, |record| record.context)
        else {
            return self.unigram_probability(token);
        };
        let record = &self.bigrams[index];
        record
            .successors
            .iter()
            .find(|successor| successor.token == token)
            .map(|successor| successor.probability as f64)
            .unwrap_or_else(|| record.backoff as f64 * self.unigram_probability(token))
    }

    fn trigram_probability(&self, first: u32, second: u32, token: u32) -> f64 {
        let key = (first, second);
        let Ok(index) = self
            .trigrams
            .binary_search_by_key(&key, |record| (record.first, record.second))
        else {
            return self.bigram_probability(second, token);
        };
        let record = &self.trigrams[index];
        record
            .successors
            .iter()
            .find(|successor| successor.token == token)
            .map(|successor| successor.probability as f64)
            .unwrap_or_else(|| record.backoff as f64 * self.bigram_probability(second, token))
    }

    fn predict(&self, first: Option<u32>, second: Option<u32>, limit: usize) -> Vec<u32> {
        let mut candidates = Vec::with_capacity(48);
        if let (Some(first), Some(second)) = (first, second)
            && let Ok(index) = self
                .trigrams
                .binary_search_by_key(&(first, second), |record| (record.first, record.second))
        {
            extend_unique(
                &mut candidates,
                self.trigrams[index]
                    .successors
                    .iter()
                    .map(|successor| successor.token),
            );
        }
        if let Some(second) = second
            && let Ok(index) = self
                .bigrams
                .binary_search_by_key(&second, |record| record.context)
        {
            extend_unique(
                &mut candidates,
                self.bigrams[index]
                    .successors
                    .iter()
                    .map(|successor| successor.token),
            );
        }
        extend_unique(&mut candidates, self.unigram_top.iter().copied());
        let mut scored: Vec<(u32, f64)> = candidates
            .into_iter()
            .filter(|token| *token > 2)
            .map(|token| {
                let probability = match (first, second) {
                    (Some(first), Some(second)) => self.trigram_probability(first, second, token),
                    (_, Some(second)) => self.bigram_probability(second, token),
                    _ => self.unigram_probability(token),
                };
                (token, probability)
            })
            .collect();
        scored.sort_unstable_by(|left, right| {
            right
                .1
                .partial_cmp(&left.1)
                .unwrap_or(Ordering::Equal)
                .then_with(|| left.0.cmp(&right.0))
        });
        scored.truncate(limit);
        scored.into_iter().map(|(token, _)| token).collect()
    }
}

fn extend_unique(values: &mut Vec<u32>, incoming: impl Iterator<Item = u32>) {
    for token in incoming {
        if !values.contains(&token) {
            values.push(token);
        }
    }
}

fn collect_keys(path: &Path, order: usize) -> io::Result<Vec<u64>> {
    let capacity = (fs::metadata(path)?.len() / 4) as usize;
    let mut keys = Vec::with_capacity(capacity);
    let mut reader = SentenceReader::open(path)?;
    while let Some(sentence) = reader.next_sentence()? {
        match order {
            2 => keys.extend(
                sentence
                    .windows(2)
                    .map(|window| pack_bigram(window[0], window[1])),
            ),
            3 => keys.extend(
                sentence
                    .windows(3)
                    .map(|window| pack_trigram(window[0], window[1], window[2])),
            ),
            _ => unreachable!(),
        }
    }
    Ok(keys)
}

fn compress_counts(keys: &[u64]) -> Vec<Counted> {
    let mut counts = Vec::new();
    let mut index = 0;
    while index < keys.len() {
        let mut end = index + 1;
        while end < keys.len() && keys[end] == keys[index] {
            end += 1;
        }
        counts.push(Counted {
            key: keys[index],
            count: (end - index).min(u32::MAX as usize) as u32,
        });
        index = end;
    }
    counts
}

fn discount_from_sorted_keys(keys: &[u64]) -> (Discount, usize) {
    let mut bins = [0_u64; 4];
    let mut unique = 0;
    let mut index = 0;
    while index < keys.len() {
        let mut end = index + 1;
        while end < keys.len() && keys[end] == keys[index] {
            end += 1;
        }
        let count = end - index;
        if count <= 4 {
            bins[count - 1] += 1;
        }
        unique += 1;
        index = end;
    }
    (modified_discount(bins), unique)
}

fn discount_from_counts(counts: &[Counted]) -> Discount {
    let mut bins = [0_u64; 4];
    for entry in counts {
        if (1..=4).contains(&entry.count) {
            bins[entry.count as usize - 1] += 1;
        }
    }
    modified_discount(bins)
}

fn modified_discount(bins: [u64; 4]) -> Discount {
    let [n1, n2, n3, n4] = bins;
    if n1 == 0 || n2 == 0 || n3 == 0 {
        return Discount {
            one: 0.75,
            two: 1.0,
            three_plus: 1.25,
            n1,
            n2,
            n3,
            n4,
        };
    }
    let y = n1 as f64 / (n1 + 2 * n2) as f64;
    let one = (1.0 - 2.0 * y * n2 as f64 / n1 as f64).clamp(0.0, 0.99);
    let two = (2.0 - 3.0 * y * n3 as f64 / n2 as f64).clamp(0.0, 1.99);
    let three_plus = if n4 == 0 {
        1.25
    } else {
        (3.0 - 4.0 * y * n4 as f64 / n3 as f64).clamp(0.0, 2.99)
    };
    Discount {
        one,
        two,
        three_plus,
        n1,
        n2,
        n3,
        n4,
    }
}

fn continuation_unigrams(counts: &[Counted], vocabulary_size: usize) -> Vec<f32> {
    let mut predecessors = vec![0_u64; vocabulary_size];
    for entry in counts {
        let (_, successor) = unpack_bigram(entry.key);
        if let Some(value) = predecessors.get_mut(successor as usize) {
            *value += 1;
        }
    }
    let total = predecessors.iter().sum::<u64>().max(1) as f64;
    predecessors
        .into_iter()
        .map(|count| (count as f64 / total) as f32)
        .collect()
}

fn top_unigrams(probabilities: &[f32], top_k: usize) -> Vec<u32> {
    let mut values: Vec<(u32, f32)> = probabilities
        .iter()
        .enumerate()
        .filter(|(token, probability)| *token > 2 && **probability > 0.0)
        .map(|(token, probability)| (token as u32, *probability))
        .collect();
    values.sort_unstable_by(|left, right| compare_successors(left.0, left.1, right.0, right.1));
    values.truncate(top_k);
    values.into_iter().map(|(token, _)| token).collect()
}

fn build_bigrams(
    counts: &[Counted],
    unigrams: &[f32],
    discount: Discount,
    threshold: u32,
    top_k: usize,
) -> Vec<BigramRecord> {
    let mut records = Vec::new();
    let mut index = 0;
    while index < counts.len() {
        let (context, _) = unpack_bigram(counts[index].key);
        let mut end = index + 1;
        while end < counts.len() && unpack_bigram(counts[end].key).0 == context {
            end += 1;
        }
        let denominator = counts[index..end]
            .iter()
            .map(|entry| entry.count as u64)
            .sum::<u64>()
            .max(1) as f64;
        let (one, two, three_plus) = count_bins(&counts[index..end]);
        let backoff = discount.removed_mass(one, two, three_plus) / denominator;
        let mut successors = Vec::new();
        for entry in &counts[index..end] {
            let (_, token) = unpack_bigram(entry.key);
            if token <= 2 || entry.count < threshold {
                continue;
            }
            let direct =
                (entry.count as f64 - discount.for_count(entry.count)).max(0.0) / denominator;
            let lower = unigrams.get(token as usize).copied().unwrap_or(0.0) as f64;
            successors.push(Successor {
                token,
                probability: (direct + backoff * lower) as f32,
            });
        }
        sort_successors(&mut successors, top_k);
        if !successors.is_empty() {
            let adjusted_backoff = renormalized_backoff(&successors, |token| {
                unigrams.get(token as usize).copied().unwrap_or(0.0) as f64
            })
            .unwrap_or(backoff);
            records.push(BigramRecord {
                context,
                backoff: adjusted_backoff as f32,
                successors,
            });
        }
        index = end;
    }
    records
}

fn write_trigrams(
    path: &Path,
    top_k: usize,
    keys: &[u64],
    bigrams: &[BigramRecord],
    unigrams: &[f32],
    discount: Discount,
    threshold: u32,
) -> io::Result<(u64, u64)> {
    let mut file = BufWriter::new(File::create(path)?);
    file.write_all(TRIGRAM_MAGIC)?;
    write_u32(&mut file, VERSION)?;
    write_u32(&mut file, top_k as u32)?;
    write_u64(&mut file, 0)?;
    write_u64(&mut file, 0)?;
    let mut contexts = 0_u64;
    let mut kept_successors = 0_u64;
    let mut index = 0;
    while index < keys.len() {
        let (first, second, _) = unpack_trigram(keys[index]);
        let mut group_end = index;
        let mut total = 0_u64;
        let mut bins = [0_u32; 3];
        let mut candidates = Vec::new();
        while group_end < keys.len() {
            let (left, middle, token) = unpack_trigram(keys[group_end]);
            if left != first || middle != second {
                break;
            }
            let mut run_end = group_end + 1;
            while run_end < keys.len() && keys[run_end] == keys[group_end] {
                run_end += 1;
            }
            let count = (run_end - group_end).min(u32::MAX as usize) as u32;
            total += count as u64;
            match count {
                1 => bins[0] += 1,
                2 => bins[1] += 1,
                _ => bins[2] += 1,
            }
            if token > 2 && count >= threshold {
                candidates.push((token, count));
            }
            group_end = run_end;
        }
        if !candidates.is_empty() {
            let denominator = total.max(1) as f64;
            let backoff = discount.removed_mass(bins[0], bins[1], bins[2]) / denominator;
            let mut successors = Vec::with_capacity(candidates.len());
            for (token, count) in candidates {
                let direct = (count as f64 - discount.for_count(count)).max(0.0) / denominator;
                let lower = bigram_probability(bigrams, unigrams, second, token);
                successors.push(Successor {
                    token,
                    probability: (direct + backoff * lower) as f32,
                });
            }
            sort_successors(&mut successors, top_k);
            let adjusted_backoff = renormalized_backoff(&successors, |token| {
                bigram_probability(bigrams, unigrams, second, token)
            })
            .unwrap_or(backoff);
            write_u32(&mut file, first)?;
            write_u32(&mut file, second)?;
            write_f32(&mut file, adjusted_backoff as f32)?;
            write_u32(&mut file, successors.len() as u32)?;
            for successor in &successors {
                write_u32(&mut file, successor.token)?;
                write_f32(&mut file, successor.probability)?;
            }
            contexts += 1;
            kept_successors += successors.len() as u64;
        }
        index = group_end;
    }
    file.flush()?;
    let mut inner = file.into_inner().map_err(|error| error.into_error())?;
    inner.seek(SeekFrom::Start(16))?;
    write_u64(&mut inner, contexts)?;
    write_u64(&mut inner, kept_successors)?;
    inner.flush()?;
    Ok((contexts, kept_successors))
}

fn bigram_probability(bigrams: &[BigramRecord], unigrams: &[f32], context: u32, token: u32) -> f64 {
    let Ok(index) = bigrams.binary_search_by_key(&context, |record| record.context) else {
        return unigrams.get(token as usize).copied().unwrap_or(0.0) as f64;
    };
    let record = &bigrams[index];
    record
        .successors
        .iter()
        .find(|successor| successor.token == token)
        .map(|successor| successor.probability as f64)
        .unwrap_or_else(|| {
            record.backoff as f64 * unigrams.get(token as usize).copied().unwrap_or(0.0) as f64
        })
}

fn count_bins(values: &[Counted]) -> (u32, u32, u32) {
    let mut bins = [0_u32; 3];
    for entry in values {
        match entry.count {
            1 => bins[0] += 1,
            2 => bins[1] += 1,
            _ => bins[2] += 1,
        }
    }
    (bins[0], bins[1], bins[2])
}

fn sort_successors(successors: &mut Vec<Successor>, top_k: usize) {
    successors.sort_unstable_by(|left, right| {
        compare_successors(left.token, left.probability, right.token, right.probability)
    });
    successors.truncate(top_k);
}

fn renormalized_backoff(
    successors: &[Successor],
    mut lower_probability: impl FnMut(u32) -> f64,
) -> Option<f64> {
    let kept_probability = successors
        .iter()
        .map(|successor| successor.probability as f64)
        .sum::<f64>();
    let kept_lower_probability = successors
        .iter()
        .map(|successor| lower_probability(successor.token))
        .sum::<f64>();
    let numerator = 1.0 - kept_probability;
    let denominator = 1.0 - kept_lower_probability;
    if numerator < -1e-6 || denominator <= 1e-12 {
        None
    } else {
        Some(numerator.max(0.0) / denominator)
    }
}

fn compare_successors(
    left_token: u32,
    left_probability: f32,
    right_token: u32,
    right_probability: f32,
) -> Ordering {
    right_probability
        .partial_cmp(&left_probability)
        .unwrap_or(Ordering::Equal)
        .then_with(|| left_token.cmp(&right_token))
}

fn write_unigrams(path: &Path, probabilities: &[f32], top: &[u32]) -> io::Result<()> {
    let mut writer = BufWriter::new(File::create(path)?);
    writer.write_all(UNIGRAM_MAGIC)?;
    write_u32(&mut writer, VERSION)?;
    write_u32(&mut writer, probabilities.len() as u32)?;
    write_u32(&mut writer, top.len() as u32)?;
    for value in probabilities {
        write_f32(&mut writer, *value)?;
    }
    for token in top {
        write_u32(&mut writer, *token)?;
    }
    writer.flush()
}

fn write_bigrams(path: &Path, top_k: usize, records: &[BigramRecord]) -> io::Result<()> {
    let successors = records
        .iter()
        .map(|record| record.successors.len() as u64)
        .sum::<u64>();
    let mut writer = BufWriter::new(File::create(path)?);
    writer.write_all(BIGRAM_MAGIC)?;
    write_u32(&mut writer, VERSION)?;
    write_u32(&mut writer, top_k as u32)?;
    write_u64(&mut writer, records.len() as u64)?;
    write_u64(&mut writer, successors)?;
    for record in records {
        write_u32(&mut writer, record.context)?;
        write_f32(&mut writer, record.backoff)?;
        write_u32(&mut writer, record.successors.len() as u32)?;
        for successor in &record.successors {
            write_u32(&mut writer, successor.token)?;
            write_f32(&mut writer, successor.probability)?;
        }
    }
    writer.flush()
}

fn read_model(path: &Path) -> io::Result<Model> {
    let (unigrams, unigram_top) = read_unigrams(&path.join("mkn-unigrams.bin"))?;
    let bigrams = read_bigrams(&path.join("mkn-bigrams.bin"))?;
    let trigrams = read_trigrams(&path.join("mkn-trigrams.bin"))?;
    Ok(Model {
        unigrams,
        unigram_top,
        bigrams,
        trigrams,
    })
}

fn read_unigrams(path: &Path) -> io::Result<(Vec<f32>, Vec<u32>)> {
    let mut reader = BufReader::new(File::open(path)?);
    check_header(&mut reader, UNIGRAM_MAGIC)?;
    let vocabulary_size = read_u32(&mut reader)? as usize;
    let top_count = read_u32(&mut reader)? as usize;
    let mut values = Vec::with_capacity(vocabulary_size);
    for _ in 0..vocabulary_size {
        values.push(read_f32(&mut reader)?);
    }
    let mut top = Vec::with_capacity(top_count);
    for _ in 0..top_count {
        top.push(read_u32(&mut reader)?);
    }
    ensure_eof(&mut reader)?;
    Ok((values, top))
}

fn read_bigrams(path: &Path) -> io::Result<Vec<BigramRecord>> {
    let mut reader = BufReader::new(File::open(path)?);
    check_header(&mut reader, BIGRAM_MAGIC)?;
    let _top_k = read_u32(&mut reader)?;
    let contexts = read_u64(&mut reader)? as usize;
    let _successors = read_u64(&mut reader)?;
    let mut records = Vec::with_capacity(contexts);
    for _ in 0..contexts {
        let context = read_u32(&mut reader)?;
        let backoff = read_f32(&mut reader)?;
        let count = read_u32(&mut reader)? as usize;
        let mut successors = Vec::with_capacity(count);
        for _ in 0..count {
            successors.push(Successor {
                token: read_u32(&mut reader)?,
                probability: read_f32(&mut reader)?,
            });
        }
        records.push(BigramRecord {
            context,
            backoff,
            successors,
        });
    }
    ensure_eof(&mut reader)?;
    Ok(records)
}

fn read_trigrams(path: &Path) -> io::Result<Vec<TrigramRecord>> {
    let mut reader = BufReader::new(File::open(path)?);
    check_header(&mut reader, TRIGRAM_MAGIC)?;
    let _top_k = read_u32(&mut reader)?;
    let contexts = read_u64(&mut reader)? as usize;
    let _successors = read_u64(&mut reader)?;
    let mut records = Vec::with_capacity(contexts);
    for _ in 0..contexts {
        let first = read_u32(&mut reader)?;
        let second = read_u32(&mut reader)?;
        let backoff = read_f32(&mut reader)?;
        let count = read_u32(&mut reader)? as usize;
        let mut successors = Vec::with_capacity(count);
        for _ in 0..count {
            successors.push(Successor {
                token: read_u32(&mut reader)?,
                probability: read_f32(&mut reader)?,
            });
        }
        records.push(TrigramRecord {
            first,
            second,
            backoff,
            successors,
        });
    }
    ensure_eof(&mut reader)?;
    Ok(records)
}

fn ensure_eof(reader: &mut impl Read) -> io::Result<()> {
    let mut trailing = [0_u8; 1];
    if reader.read(&mut trailing)? != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "trailing bytes in MKN model",
        ));
    }
    Ok(())
}

fn check_header(reader: &mut impl Read, expected: &[u8; 8]) -> io::Result<()> {
    let mut magic = [0_u8; 8];
    reader.read_exact(&mut magic)?;
    if &magic != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid MKN model magic",
        ));
    }
    let version = read_u32(reader)?;
    if version != VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported MKN model version {version}"),
        ));
    }
    Ok(())
}

fn write_f32(writer: &mut impl Write, value: f32) -> io::Result<()> {
    writer.write_all(&value.to_le_bytes())
}

fn read_f32(reader: &mut impl Read) -> io::Result<f32> {
    let mut bytes = [0_u8; 4];
    reader.read_exact(&mut bytes)?;
    Ok(f32::from_le_bytes(bytes))
}

fn read_vocabulary_size(path: &Path) -> io::Result<usize> {
    let reader = BufReader::new(File::open(path)?);
    Ok(reader.lines().count().saturating_sub(1))
}

fn pack_bigram(first: u32, second: u32) -> u64 {
    ((first as u64) << 32) | second as u64
}

fn unpack_bigram(key: u64) -> (u32, u32) {
    ((key >> 32) as u32, key as u32)
}

fn pack_trigram(first: u32, second: u32, third: u32) -> u64 {
    ((first as u64) << (ID_BITS * 2)) | ((second as u64) << ID_BITS) | third as u64
}

fn unpack_trigram(key: u64) -> (u32, u32, u32) {
    (
        (key >> (ID_BITS * 2)) as u32,
        ((key >> ID_BITS) & ID_MASK) as u32,
        (key & ID_MASK) as u32,
    )
}

fn write_discount_json(
    writer: &mut impl Write,
    name: &str,
    discount: Discount,
    comma: bool,
) -> io::Result<()> {
    writeln!(
        writer,
        "  \"{name}_discount\": {{\"d1\": {:.8}, \"d2\": {:.8}, \"d3plus\": {:.8}, \"n1\": {}, \"n2\": {}, \"n3\": {}, \"n4\": {}}}{}",
        discount.one,
        discount.two,
        discount.three_plus,
        discount.n1,
        discount.n2,
        discount.n3,
        discount.n4,
        if comma { "," } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_trigram_round_trips_maximum_supported_ids() {
        let values = ((1 << ID_BITS) - 1, 123_456, 2);
        assert_eq!(
            unpack_trigram(pack_trigram(values.0, values.1, values.2)),
            values
        );
    }

    #[test]
    fn modified_discounts_are_bounded() {
        let discount = modified_discount([100, 40, 20, 10]);
        assert!((0.0..1.0).contains(&discount.one));
        assert!((0.0..2.0).contains(&discount.two));
        assert!((0.0..3.0).contains(&discount.three_plus));
    }

    #[test]
    fn vote_order_is_probability_then_token_id() {
        let mut values = vec![
            Successor {
                token: 9,
                probability: 0.2,
            },
            Successor {
                token: 4,
                probability: 0.2,
            },
            Successor {
                token: 7,
                probability: 0.5,
            },
        ];
        sort_successors(&mut values, 3);
        assert_eq!(
            values.iter().map(|value| value.token).collect::<Vec<_>>(),
            vec![7, 4, 9]
        );
    }

    #[test]
    fn pruned_backoff_preserves_probability_mass() {
        let values = vec![
            Successor {
                token: 3,
                probability: 0.4,
            },
            Successor {
                token: 4,
                probability: 0.2,
            },
        ];
        let backoff = renormalized_backoff(&values, |token| match token {
            3 => 0.2,
            4 => 0.1,
            _ => 0.0,
        })
        .unwrap();
        assert!((backoff - (0.4 / 0.7)).abs() < 1e-6);
        assert!((0.6 + backoff * 0.7 - 1.0).abs() < 1e-6);
    }
}
