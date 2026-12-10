use crate::binary::{ORDER_MAGIC, SentenceReader, VERSION, write_u32, write_u64};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::time::Instant;

type Key = [u32; 5];

#[derive(Debug)]
struct Entry {
    key: Key,
    count: u32,
}

#[derive(Debug)]
struct OrderStats {
    order: usize,
    threshold: u32,
    observed: u64,
    unique_fingerprints: usize,
    retained_ngrams: usize,
    contexts: u64,
    successors: u64,
    bytes: u64,
    seconds: f64,
}

pub fn run(
    encoded: &Path,
    vocab: &Path,
    output: &Path,
    order: usize,
    thresholds: &[u32],
    top_k: usize,
) -> io::Result<()> {
    if !(1..=5).contains(&order) || thresholds.len() != order {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "order must be 1..=5 and thresholds must contain exactly order values",
        ));
    }
    if thresholds.contains(&0) || !(1..=64).contains(&top_k) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "thresholds must be positive and top-k must be 1..=64",
        ));
    }
    fs::create_dir_all(output)?;
    fs::copy(vocab, output.join("vocab.tsv"))?;
    let vocabulary_size = read_vocabulary_size(vocab)?;
    let mut stats = Vec::new();
    for current_order in 1..=order {
        let started = Instant::now();
        let threshold = thresholds[current_order - 1];
        eprintln!("order {current_order}: threshold={threshold}, fingerprint pass");
        let (observed, fingerprints) = fingerprint_candidates(encoded, current_order, threshold)?;
        eprintln!(
            "order {current_order}: observed={observed}, candidate fingerprints={}",
            fingerprints.len()
        );
        let mut counts = exact_counts(encoded, current_order, threshold, &fingerprints)?;
        let unique_fingerprints = fingerprints.len();
        counts.retain(|key, count| *count >= threshold && key[current_order - 1] > 2);
        let mut entries: Vec<Entry> = counts
            .into_iter()
            .map(|(key, count)| Entry { key, count })
            .collect();
        entries.sort_unstable_by(|left, right| compare_entries(left, right, current_order));
        let section_path = output.join(format!("order-{current_order}.bin"));
        let (contexts, successors, bytes) =
            write_order_section(&section_path, current_order, top_k, &entries)?;
        let order_stats = OrderStats {
            order: current_order,
            threshold,
            observed,
            unique_fingerprints,
            retained_ngrams: entries.len(),
            contexts,
            successors,
            bytes,
            seconds: started.elapsed().as_secs_f64(),
        };
        eprintln!("order {current_order} complete: {order_stats:?}");
        stats.push(order_stats);
    }
    write_report(output, vocabulary_size, order, thresholds, top_k, &stats)?;
    println!(
        "trained pruned {order}-gram package in {}",
        output.display()
    );
    Ok(())
}

fn read_vocabulary_size(path: &Path) -> io::Result<usize> {
    let reader = BufReader::new(File::open(path)?);
    let mut lines = 0_usize;
    for line in reader.lines() {
        line?;
        lines += 1;
    }
    Ok(lines.saturating_sub(1))
}

fn for_each_ngram(path: &Path, order: usize, mut callback: impl FnMut(Key)) -> io::Result<u64> {
    let mut reader = SentenceReader::open(path)?;
    let mut observed = 0_u64;
    while let Some(sentence) = reader.next_sentence()? {
        if sentence.len() < order {
            continue;
        }
        for window in sentence.windows(order) {
            let mut key = [0_u32; 5];
            key[..order].copy_from_slice(window);
            callback(key);
            observed += 1;
        }
        if observed > 0 && observed.is_multiple_of(25_000_000) {
            eprintln!("order {order}: processed {observed} n-grams");
        }
    }
    Ok(observed)
}

fn fingerprint(key: &Key, order: usize) -> u64 {
    let mut hash = 0xcbf29ce484222325_u64 ^ order as u64;
    for value in &key[..order] {
        for byte in value.to_le_bytes() {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    hash
}

fn fingerprint_candidates(
    path: &Path,
    order: usize,
    threshold: u32,
) -> io::Result<(u64, HashMap<u64, u32>)> {
    let mut candidates: HashMap<u64, u32> = HashMap::new();
    let observed = for_each_ngram(path, order, |key| {
        let count = candidates.entry(fingerprint(&key, order)).or_default();
        if *count < threshold {
            *count += 1;
        }
    })?;
    candidates.retain(|_, count| *count >= threshold);
    Ok((observed, candidates))
}

fn exact_counts(
    path: &Path,
    order: usize,
    threshold: u32,
    candidates: &HashMap<u64, u32>,
) -> io::Result<HashMap<Key, u32>> {
    let mut counts: HashMap<Key, u32> = HashMap::new();
    for_each_ngram(path, order, |key| {
        if threshold == 1 || candidates.contains_key(&fingerprint(&key, order)) {
            let count = counts.entry(key).or_default();
            *count = count.saturating_add(1);
        }
    })?;
    Ok(counts)
}

fn compare_entries(left: &Entry, right: &Entry, order: usize) -> Ordering {
    let context_order = order - 1;
    left.key[..context_order]
        .cmp(&right.key[..context_order])
        .then_with(|| right.count.cmp(&left.count))
        .then_with(|| left.key[context_order].cmp(&right.key[context_order]))
}

fn same_context(left: &Entry, right: &Entry, order: usize) -> bool {
    left.key[..order - 1] == right.key[..order - 1]
}

fn write_order_section(
    path: &Path,
    order: usize,
    top_k: usize,
    entries: &[Entry],
) -> io::Result<(u64, u64, u64)> {
    let mut contexts = 0_u64;
    let mut successors = 0_u64;
    let mut index = 0_usize;
    while index < entries.len() {
        let mut end = index + 1;
        while end < entries.len() && same_context(&entries[index], &entries[end], order) {
            end += 1;
        }
        contexts += 1;
        successors += (end - index).min(top_k) as u64;
        index = end;
    }

    let file = File::create(path)?;
    let mut writer = BufWriter::new(file);
    writer.write_all(ORDER_MAGIC)?;
    write_u32(&mut writer, VERSION)?;
    write_u32(&mut writer, order as u32)?;
    write_u32(&mut writer, top_k as u32)?;
    write_u32(&mut writer, 0)?;
    write_u64(&mut writer, contexts)?;
    write_u64(&mut writer, successors)?;

    index = 0;
    while index < entries.len() {
        let mut end = index + 1;
        while end < entries.len() && same_context(&entries[index], &entries[end], order) {
            end += 1;
        }
        for context_id in &entries[index].key[..order - 1] {
            write_u32(&mut writer, *context_id)?;
        }
        let kept = (end - index).min(top_k);
        write_u32(&mut writer, kept as u32)?;
        for entry in &entries[index..index + kept] {
            write_u32(&mut writer, entry.key[order - 1])?;
            write_u32(&mut writer, entry.count)?;
        }
        index = end;
    }
    writer.flush()?;
    let bytes = fs::metadata(path)?.len();
    Ok((contexts, successors, bytes))
}

fn write_report(
    output: &Path,
    vocabulary_size: usize,
    order: usize,
    thresholds: &[u32],
    top_k: usize,
    stats: &[OrderStats],
) -> io::Result<()> {
    let mut writer = BufWriter::new(File::create(output.join("model.json"))?);
    writeln!(writer, "{{")?;
    writeln!(writer, "  \"schema_version\": 1,")?;
    writeln!(writer, "  \"model_type\": \"pruned-top-successor-ngram\",")?;
    writeln!(writer, "  \"order\": {order},")?;
    writeln!(writer, "  \"top_k\": {top_k},")?;
    writeln!(writer, "  \"vocabulary_size\": {vocabulary_size},")?;
    writeln!(
        writer,
        "  \"thresholds\": [{}],",
        thresholds
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    )?;
    writeln!(writer, "  \"orders\": [")?;
    for (index, item) in stats.iter().enumerate() {
        let comma = if index + 1 == stats.len() { "" } else { "," };
        writeln!(
            writer,
            "    {{\"order\": {}, \"threshold\": {}, \"observed\": {}, \"candidate_fingerprints\": {}, \"retained_ngrams\": {}, \"contexts\": {}, \"successors\": {}, \"bytes\": {}, \"seconds\": {:.3}}}{comma}",
            item.order,
            item.threshold,
            item.observed,
            item.unique_fingerprints,
            item.retained_ngrams,
            item.contexts,
            item.successors,
            item.bytes,
            item.seconds
        )?;
    }
    writeln!(writer, "  ]")?;
    writeln!(writer, "}}")?;
    writer.flush()
}
