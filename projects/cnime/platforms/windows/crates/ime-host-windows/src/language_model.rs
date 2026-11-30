//! Frozen general-language evidence. Pinyin edit costs and lexical score units remain explicit.
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

use memmap2::{Mmap, MmapOptions};

const BITS: usize = 12;
const MASK: u64 = (1 << BITS) - 1;
const MAX_BYTES: u64 = 512 * 1024 * 1024;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl Cursor<'_> {
    fn take(&mut self, count: usize) -> io::Result<&[u8]> {
        let end = self
            .offset
            .checked_add(count)
            .ok_or_else(|| invalid("language offset overflow"))?;
        let value = self
            .bytes
            .get(self.offset..end)
            .ok_or_else(|| invalid("truncated language package"))?;
        self.offset = end;
        Ok(value)
    }
    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn f64(&mut self) -> io::Result<f64> {
        Ok(f64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
}

#[derive(Debug)]
struct Table {
    keys: usize,
    values: usize,
    count: usize,
}
impl Table {
    fn key(&self, bytes: &[u8], index: usize) -> u64 {
        let start = self.keys + index * 8;
        u64::from_le_bytes(bytes[start..start + 8].try_into().unwrap())
    }
    fn value(&self, bytes: &[u8], index: usize) -> f64 {
        let start = self.values + index * 4;
        f64::from(f32::from_le_bytes(
            bytes[start..start + 4].try_into().unwrap(),
        ))
    }
    fn read(cursor: &mut Cursor<'_>, count: usize, key_bits: usize) -> io::Result<Self> {
        if count > 32_000_000 {
            return Err(invalid("language table exceeds bound"));
        }
        let keys = cursor.offset;
        cursor.take(
            count
                .checked_mul(8)
                .ok_or_else(|| invalid("language table overflow"))?,
        )?;
        let values = cursor.offset;
        cursor.take(count * 4)?;
        let table = Self {
            keys,
            values,
            count,
        };
        for index in 0..count {
            let key = table.key(cursor.bytes, index);
            let value = table.value(cursor.bytes, index);
            if key >> key_bits != 0
                || (index > 0 && table.key(cursor.bytes, index - 1) >= key)
                || !value.is_finite()
                || !(0.0..=1.0).contains(&value)
            {
                return Err(invalid("invalid language table key or probability"));
            }
        }
        Ok(table)
    }
    fn lookup(&self, bytes: &[u8], key: u64, fallback: f64) -> f64 {
        let (mut left, mut right) = (0, self.count);
        while left < right {
            let middle = left + (right - left) / 2;
            match self.key(bytes, middle).cmp(&key) {
                std::cmp::Ordering::Less => left = middle + 1,
                std::cmp::Ordering::Greater => right = middle,
                std::cmp::Ordering::Equal => return self.value(bytes, middle),
            }
        }
        fallback
    }
}

struct Ngram {
    unigram: Vec<f64>,
    tables: Vec<(Table, Table)>,
}
impl Ngram {
    fn read(cursor: &mut Cursor<'_>, expected_order: usize) -> io::Result<Self> {
        let vocabulary = cursor.u32()? as usize;
        let order = cursor.u32()? as usize;
        if !(3..=4096).contains(&vocabulary) || order != expected_order {
            return Err(invalid("invalid language shape"));
        }
        let unigram = cursor
            .take(vocabulary * 4)?
            .chunks_exact(4)
            .map(|raw| f64::from(f32::from_le_bytes(raw.try_into().unwrap())))
            .collect::<Vec<_>>();
        if unigram
            .iter()
            .any(|value| !value.is_finite() || *value <= 0.0 || *value > 1.0)
        {
            return Err(invalid("invalid unigram probability"));
        }
        let mut tables = Vec::new();
        for level in 2..=order {
            let events =
                usize::try_from(cursor.u64()?).map_err(|_| invalid("language count overflow"))?;
            let contexts =
                usize::try_from(cursor.u64()?).map_err(|_| invalid("language count overflow"))?;
            tables.push((
                Table::read(cursor, events, level * BITS)?,
                Table::read(cursor, contexts, (level - 1) * BITS)?,
            ));
        }
        Ok(Self { unigram, tables })
    }
    fn probability(&self, bytes: &[u8], full_key: u64) -> f64 {
        let token = (full_key & MASK) as usize;
        let mut value = self.unigram[token];
        for (index, (events, contexts)) in self.tables.iter().enumerate() {
            let key = full_key & ((1_u64 << ((index + 2) * BITS)) - 1);
            value =
                events.lookup(bytes, key, 0.0) + contexts.lookup(bytes, key >> BITS, 1.0) * value;
        }
        value.max(1e-30)
    }
}

pub struct LanguageCandidate<'a> {
    pub text: &'a str,
    pub base_log_score: f64,
    pub correction_cost: u16,
}

#[derive(Clone, Copy, Debug)]
pub struct LanguageScore {
    pub character: f64,
    pub class: f64,
    pub combined: f64,
    pub eligible: bool,
}

pub struct LanguageModel {
    bytes: Mmap,
    _file: File,
    characters: HashMap<char, u16>,
    character: Ngram,
    classes: Ngram,
    words: HashMap<String, Option<(f64, u16)>>,
    unknown_class: u16,
    default_word_score: f64,
    character_weight: f64,
    class_weight: f64,
    margin: f64,
    class_mode: u32,
    minimum_characters: usize,
}

fn han(character: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&character) || ('\u{4e00}'..='\u{9fff}').contains(&character)
}

fn context_tail(context: &str, maximum: usize) -> String {
    context
        .chars()
        .rev()
        .take_while(|character| han(*character))
        .take(maximum)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

impl LanguageModel {
    pub fn load(path: &Path) -> io::Result<Self> {
        // Deny writes/deletion while the immutable package is mapped, including from other hosts.
        let file = OpenOptions::new().read(true).share_mode(1).open(path)?;
        if file.metadata()?.len() > MAX_BYTES {
            return Err(invalid("language package exceeds 512 MiB"));
        }
        // SAFETY: the retained file handle denies concurrent writes and deletion for this mapping.
        let bytes = unsafe { MmapOptions::new().map(&file)? };
        let mut cursor = Cursor {
            bytes: &bytes,
            offset: 0,
        };
        if cursor.take(8)? != b"CNIMELM1" || cursor.u32()? != 1 {
            return Err(invalid("unsupported language package"));
        }
        let minimum_characters = cursor.u32()? as usize;
        let character_weight = cursor.f64()?;
        let class_weight = cursor.f64()?;
        let margin = cursor.f64()?;
        let class_mode = cursor.u32()?;
        let vocabulary = cursor.u32()? as usize;
        if !(1..=16).contains(&minimum_characters)
            || class_mode > 2
            || !(3..=4096).contains(&vocabulary)
            || [character_weight, class_weight, margin]
                .iter()
                .any(|value| !value.is_finite() || !(0.0..=32.0).contains(value))
        {
            return Err(invalid("invalid frozen language parameters"));
        }
        let mut characters = HashMap::new();
        for index in 0..vocabulary {
            let code = cursor.u32()?;
            if index < 3 {
                if code != index as u32 {
                    return Err(invalid("invalid special character ID"));
                }
            } else {
                let character = char::from_u32(code)
                    .filter(|character| han(*character))
                    .ok_or_else(|| invalid("invalid language character"))?;
                if characters.insert(character, index as u16).is_some() {
                    return Err(invalid("duplicate language character"));
                }
            }
        }
        let character = Ngram::read(&mut cursor, 5)?;
        let classes = Ngram::read(&mut cursor, 4)?;
        if character.unigram.len() != vocabulary || classes.unigram.len() > 128 {
            return Err(invalid("language vocabulary mismatch"));
        }
        let default_word_score = cursor.f64()?;
        let unknown_class = cursor.u32()? as usize;
        let word_count = cursor.u32()? as usize;
        if !default_word_score.is_finite()
            || default_word_score >= 0.0
            || unknown_class >= classes.unigram.len()
            || word_count > 500_000
        {
            return Err(invalid("invalid language tokenizer shape"));
        }
        let mut words = HashMap::new();
        for _ in 0..word_count {
            let length = cursor.u16()? as usize;
            let tag = cursor.u16()?;
            let score = cursor.f64()?;
            if length == 0
                || length > 512
                || usize::from(tag) >= classes.unigram.len()
                || !score.is_finite()
                || score > 0.0
            {
                return Err(invalid("invalid tokenizer entry"));
            }
            let word = std::str::from_utf8(cursor.take(length)?)
                .map_err(|_| invalid("invalid tokenizer UTF-8"))?
                .to_owned();
            if !word.chars().all(han) {
                return Err(invalid("non-Han tokenizer entry"));
            }
            for (end, _) in word.char_indices().skip(1) {
                words.entry(word[..end].to_owned()).or_insert(None);
            }
            if words
                .insert(word, Some((score, tag)))
                .is_some_and(|entry| entry.is_some())
            {
                return Err(invalid("duplicate tokenizer word"));
            }
        }
        if cursor.offset != bytes.len() {
            return Err(invalid("unexpected language trailing bytes"));
        }
        Ok(Self {
            bytes,
            _file: file,
            characters,
            character,
            classes,
            words,
            unknown_class: unknown_class as u16,
            default_word_score,
            character_weight,
            class_weight,
            margin,
            class_mode,
            minimum_characters,
        })
    }

    fn tokenize(&self, text: &str) -> Vec<u16> {
        let mut offsets = text
            .char_indices()
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        offsets.push(text.len());
        let length = offsets.len() - 1;
        let mut route = vec![(0.0_f64, length, self.unknown_class); length + 1];
        for start in (0..length).rev() {
            let mut best: Option<(f64, usize, u16)> = None;
            for end in start + 1..=length {
                let Some(entry) = self.words.get(&text[offsets[start]..offsets[end]]) else {
                    break;
                };
                if let Some((score, tag)) = entry {
                    let value = (*score + route[end].0, end, *tag);
                    if best.is_none_or(|old| value.0 > old.0 || (value.0 == old.0 && end > old.1)) {
                        best = Some(value);
                    }
                }
            }
            route[start] = best.unwrap_or((
                self.default_word_score + route[start + 1].0,
                start + 1,
                self.unknown_class,
            ));
        }
        let mut result = Vec::new();
        let mut index = 0;
        while index < length {
            result.push(route[index].2);
            index = route[index].1;
        }
        result
    }

    pub fn score(&self, context: &str, candidates: &[LanguageCandidate<'_>]) -> Vec<LanguageScore> {
        let suffix = context_tail(context, 4);
        let mut history = vec![1_u16; 4_usize.saturating_sub(suffix.chars().count())];
        history.extend(
            suffix
                .chars()
                .map(|character| self.characters.get(&character).copied().unwrap_or(0)),
        );
        let character_context = history
            .iter()
            .fold(0_u64, |key, id| (key << BITS) | u64::from(*id));
        let class_suffix = self.tokenize(&context_tail(context, 64));
        let class_suffix = &class_suffix[class_suffix.len().saturating_sub(3)..];
        let class_context = std::iter::repeat_n(1_u16, 3 - class_suffix.len())
            .chain(class_suffix.iter().copied())
            .fold(0_u64, |key, id| (key << BITS) | u64::from(id));
        let mut cache = HashMap::<u64, f64>::new();
        candidates
            .iter()
            .map(|candidate| {
                let mut key = character_context;
                let mut character_score = 0.0;
                let mut eligible = candidate.text.chars().count() >= self.minimum_characters
                    && candidate.base_log_score.is_finite();
                for character in candidate.text.chars() {
                    let token = self.characters.get(&character).copied().unwrap_or(0);
                    eligible &= token != 0;
                    key = ((key << BITS) | u64::from(token)) & ((1_u64 << 60) - 1);
                    character_score += *cache
                        .entry(key)
                        .or_insert_with(|| self.character.probability(&self.bytes, key).ln());
                }
                let tags = self.tokenize(candidate.text);
                let mut key = class_context;
                let mut class_score = 0.0;
                for tag in &tags {
                    key = ((key << BITS) | u64::from(*tag)) & ((1_u64 << 48) - 1);
                    class_score += self.classes.probability(&self.bytes, key).ln();
                    if self.class_mode == 2 {
                        class_score -= self.classes.unigram[usize::from(*tag)].ln();
                    }
                }
                if self.class_mode == 1 {
                    class_score /= tags.len().max(1) as f64;
                }
                let combined = candidate.base_log_score
                    - 3.0 * f64::from(candidate.correction_cost) / 100.0
                    + self.character_weight * character_score
                    + self.class_weight * class_score;
                LanguageScore {
                    character: character_score,
                    class: class_score,
                    combined,
                    eligible,
                }
            })
            .collect()
    }

    pub fn select(&self, scores: &[LanguageScore], baseline: usize) -> Option<usize> {
        if self.character_weight == 0.0 && self.class_weight == 0.0 {
            return None;
        }
        let base = scores.get(baseline).filter(|score| score.eligible)?;
        let selected = scores
            .iter()
            .enumerate()
            .filter(|(_, score)| score.eligible)
            .max_by(|(left_index, left), (right_index, right)| {
                left.combined
                    .total_cmp(&right.combined)
                    .then_with(|| right_index.cmp(left_index))
            })?;
        (selected.0 != baseline && selected.1.combined - base.combined >= self.margin)
            .then_some(selected.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Vec<u8> {
        let mut bytes = b"CNIMELM1".to_vec();
        for value in [1_u32, 1] {
            bytes.extend(value.to_le_bytes());
        }
        for value in [0.5_f64, 0.0, 0.0] {
            bytes.extend(value.to_le_bytes());
        }
        for value in [0_u32, 5, 0, 1, 2, '甲' as u32, '乙' as u32] {
            bytes.extend(value.to_le_bytes());
        }
        for (vocabulary, order) in [(5_u32, 5_u32), (3, 4)] {
            bytes.extend(vocabulary.to_le_bytes());
            bytes.extend(order.to_le_bytes());
            for _ in 0..vocabulary {
                bytes.extend((1.0_f32 / vocabulary as f32).to_le_bytes());
            }
            for _ in 2..=order {
                bytes.extend(0_u64.to_le_bytes());
                bytes.extend(0_u64.to_le_bytes());
            }
        }
        bytes.extend((-20.0_f64).to_le_bytes());
        bytes.extend(2_u32.to_le_bytes());
        bytes.extend(0_u32.to_le_bytes());
        bytes
    }
    fn with_file(bytes: &[u8], action: impl FnOnce(&Path)) {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("cnime-language-{}-{nonce}.bin", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        std::io::Write::write_all(&mut file, bytes).unwrap();
        drop(file);
        action(&path);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn language_scores_keep_edit_cost_separate_and_reject_unknown_promotions() {
        with_file(&fixture(), |path| {
            let model = LanguageModel::load(path).unwrap();
            let scores = model.score(
                "",
                &[
                    LanguageCandidate {
                        text: "甲乙",
                        base_log_score: 10.0,
                        correction_cost: 0,
                    },
                    LanguageCandidate {
                        text: "甲乙",
                        base_log_score: 10.0,
                        correction_cost: 180,
                    },
                    LanguageCandidate {
                        text: "丙",
                        base_log_score: 1000.0,
                        correction_cost: 0,
                    },
                ],
            );
            assert!((scores[0].character - scores[1].character).abs() < 1e-12);
            assert!((scores[0].combined - scores[1].combined - 5.4).abs() < 1e-12);
            assert!(!scores[2].eligible);
            assert_eq!(model.select(&scores, 1), Some(0));
            assert_eq!(model.select(&scores, 2), None);
            assert_eq!(model.select(&scores, 0), None);
        });
    }
    #[test]
    fn partial_sentence_score_does_not_add_a_fake_end_marker() {
        with_file(&fixture(), |path| {
            let model = LanguageModel::load(path).unwrap();
            let score = |context, text| {
                model.score(
                    context,
                    &[LanguageCandidate {
                        text,
                        base_log_score: 0.0,
                        correction_cost: 0,
                    }],
                )[0]
                .character
            };
            assert!((score("", "甲乙") - score("", "甲") - score("甲", "乙")).abs() < 1e-12);
        });
    }
    #[test]
    fn malformed_or_truncated_models_fail_closed() {
        let mut invalid_magic = fixture();
        invalid_magic[0] = 0;
        let mut invalid_weight = fixture();
        invalid_weight[16..24].copy_from_slice(&f64::NAN.to_le_bytes());
        let mut invalid_vocabulary = fixture();
        invalid_vocabulary[44..48].copy_from_slice(&5000_u32.to_le_bytes());
        let mut truncated = fixture();
        truncated.pop();
        for bytes in [invalid_magic, invalid_weight, invalid_vocabulary, truncated] {
            with_file(&bytes, |path| assert!(LanguageModel::load(path).is_err()));
        }
    }
}
