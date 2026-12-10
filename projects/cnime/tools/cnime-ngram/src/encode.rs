use crate::binary::{TOKEN_MAGIC, VERSION, write_u32};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;

const UNK: &str = "<unk>";
const BOS: &str = "<s>";
const EOS: &str = "</s>";

#[derive(Debug)]
struct SplitStats {
    sentences: u64,
    input_tokens: u64,
    unknown_tokens: u64,
    encoded_bytes: u64,
}

pub fn run(source: &Path, output: &Path, min_count: u32, max_vocab: usize) -> io::Result<()> {
    if min_count == 0 || max_vocab < 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "min-count must be positive and max-vocab must be at least 4",
        ));
    }
    fs::create_dir_all(output)?;
    let train_path = source.join("train.tokens.txt");
    let mut counts: HashMap<String, u32> = HashMap::new();
    let reader = BufReader::new(File::open(&train_path)?);
    let mut total_tokens = 0_u64;
    for line in reader.lines() {
        for token in line?.split_whitespace() {
            if let Some(count) = counts.get_mut(token) {
                *count = count.saturating_add(1);
            } else {
                counts.insert(token.to_owned(), 1);
            }
            total_tokens += 1;
        }
        if total_tokens > 0 && total_tokens.is_multiple_of(10_000_000) {
            eprintln!("vocabulary pass: {total_tokens} tokens");
        }
    }
    eprintln!(
        "vocabulary pass complete: {} tokens, {} unique",
        total_tokens,
        counts.len()
    );

    let mut candidates: Vec<(String, u32)> = counts
        .into_iter()
        .filter(|(token, count)| *count >= min_count && !matches!(token.as_str(), UNK | BOS | EOS))
        .collect();
    candidates.sort_unstable_by(|(left_token, left_count), (right_token, right_count)| {
        right_count
            .cmp(left_count)
            .then_with(|| left_token.cmp(right_token))
    });
    candidates.truncate(max_vocab - 3);

    let mut vocabulary = Vec::with_capacity(candidates.len() + 3);
    vocabulary.push((UNK.to_owned(), 0));
    vocabulary.push((BOS.to_owned(), 0));
    vocabulary.push((EOS.to_owned(), 0));
    vocabulary.extend(candidates);
    let ids: HashMap<&str, u32> = vocabulary
        .iter()
        .enumerate()
        .map(|(id, (token, _))| (token.as_str(), id as u32))
        .collect();

    let vocab_path = output.join("vocab.tsv");
    let mut vocab_writer = BufWriter::new(File::create(&vocab_path)?);
    writeln!(vocab_writer, "id\ttoken\ttrain_count")?;
    for (id, (token, count)) in vocabulary.iter().enumerate() {
        writeln!(vocab_writer, "{id}\t{token}\t{count}")?;
    }
    vocab_writer.flush()?;

    let mut split_stats = Vec::new();
    for split in ["train", "validation", "test"] {
        let stats = encode_split(
            &source.join(format!("{split}.tokens.txt")),
            &output.join(format!("{split}.tokens.bin")),
            &ids,
        )?;
        eprintln!(
            "{split}: sentences={} tokens={} unknown={} bytes={}",
            stats.sentences, stats.input_tokens, stats.unknown_tokens, stats.encoded_bytes
        );
        split_stats.push((split, stats));
    }

    let mut report = BufWriter::new(File::create(output.join("encoded-corpus.json"))?);
    writeln!(report, "{{")?;
    writeln!(report, "  \"schema_version\": 1,")?;
    writeln!(report, "  \"vocabulary_size\": {},", vocabulary.len())?;
    writeln!(report, "  \"minimum_train_count\": {min_count},")?;
    writeln!(report, "  \"maximum_vocabulary\": {max_vocab},")?;
    writeln!(report, "  \"training_tokens\": {total_tokens},")?;
    writeln!(report, "  \"splits\": {{")?;
    for (index, (name, stats)) in split_stats.iter().enumerate() {
        let comma = if index + 1 == split_stats.len() {
            ""
        } else {
            ","
        };
        writeln!(
            report,
            "    \"{name}\": {{\"sentences\": {}, \"tokens\": {}, \"unknown_tokens\": {}, \"bytes\": {}}}{comma}",
            stats.sentences, stats.input_tokens, stats.unknown_tokens, stats.encoded_bytes
        )?;
    }
    writeln!(report, "  }}")?;
    writeln!(report, "}}")?;
    report.flush()?;
    println!(
        "encoded vocabulary={} train_tokens={}",
        vocabulary.len(),
        total_tokens
    );
    Ok(())
}

fn encode_split(input: &Path, output: &Path, ids: &HashMap<&str, u32>) -> io::Result<SplitStats> {
    let reader = BufReader::new(File::open(input)?);
    let mut writer = BufWriter::new(File::create(output)?);
    writer.write_all(TOKEN_MAGIC)?;
    write_u32(&mut writer, VERSION)?;
    let mut stats = SplitStats {
        sentences: 0,
        input_tokens: 0,
        unknown_tokens: 0,
        encoded_bytes: 12,
    };
    for line in reader.lines() {
        let line = line?;
        let token_count = line.split_whitespace().count();
        let mut sentence = Vec::with_capacity(token_count + 2);
        sentence.push(1_u32);
        for token in line.split_whitespace() {
            let id = ids.get(token).copied().unwrap_or(0);
            stats.input_tokens += 1;
            if id == 0 {
                stats.unknown_tokens += 1;
            }
            sentence.push(id);
        }
        sentence.push(2_u32);
        write_u32(&mut writer, sentence.len() as u32)?;
        for id in sentence {
            write_u32(&mut writer, id)?;
        }
        stats.sentences += 1;
        stats.encoded_bytes += 4 + (token_count as u64 + 2) * 4;
    }
    writer.flush()?;
    Ok(stats)
}
