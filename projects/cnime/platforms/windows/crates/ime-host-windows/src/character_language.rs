//! Primary-column character language model (CNIMECL2).
//!
//! One interpolated character n-gram from the frozen general-corpus train bucket. Each table is
//! split into radix buckets by its high key bits; only the low bits and a 16-bit quantized
//! negative log value are stored per entry. Lookups therefore touch the small bucket index and a
//! short contiguous range instead of a binary search over the whole mapped table. Version 2 adds
//! the preceding-clause association section, version 3 the pronoun agreement section after it and
//! version 4 the decision ranker section (`decision_ranker.rs`) after that. Version 5 has the
//! sections of version 4; each of its tables states its own bucket bits and stores either the
//! 16-bit values or 8-bit codes into a 256-level codebook of such values (docs/128).
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

use memmap2::{Mmap, MmapOptions};

const MAGIC: &[u8; 8] = b"CNIMECL2";
const VERSION: u32 = 1;
const VERSION_WITH_ASSOCIATION: u32 = 2;
/// Version 2 followed by the pronoun agreement section (`pronoun_agreement.rs`).
const VERSION_WITH_PRONOUN: u32 = 3;
/// Version 3 followed by the decision ranker section.
const VERSION_WITH_RANKER: u32 = 4;
/// Version 4 whose tables carry their own bucket bits and value width.
const VERSION_WITH_CODED_TABLES: u32 = 5;
const CODEBOOK_LEVELS: usize = 256;
const MAX_TABLE_RADIX_BITS: u32 = 24;
const PRONOUN_FEATURE_VERSION: u32 = 1;
const PRONOUN_WEIGHT_SCALE: f64 = 1024.0;
const MAX_PRONOUN_FEATURES: u32 = 8_000_000;
const ASSOCIATION_SCALE: f64 = 256.0;
const MAX_ASSOCIATION_TARGETS: u32 = 200_000;
const MAX_ASSOCIATION_FEATURES: u32 = 8_000_000;
const ASSOCIATION_CLAUSE_CHARACTERS: usize = 24;
const MAX_ASSOCIATION_SCORE: f64 = 12.0;
const MAX_BYTES: u64 = 256 * 1024 * 1024;
const MAX_TABLE_ENTRIES: u64 = 64_000_000;
const QUANT_SCALE: f64 = 1024.0;
const UNKNOWN: u16 = 0;
const BOS: u16 = 1;
/// Floor for a character outside the model vocabulary. Callers must still treat such
/// candidates as unscored for promotion; the floor only keeps comparisons finite.
pub(crate) const UNKNOWN_CHARACTER_LOG_PROBABILITY: f64 = -16.0;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn han(character: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&character) || ('\u{4e00}'..='\u{9fff}').contains(&character)
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl Reader<'_> {
    fn take(&mut self, count: usize) -> io::Result<&[u8]> {
        let end = self
            .offset
            .checked_add(count)
            .ok_or_else(|| invalid("language offset overflow"))?;
        let value = self
            .bytes
            .get(self.offset..end)
            .ok_or_else(|| invalid("truncated language model"))?;
        self.offset = end;
        Ok(value)
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
}

#[derive(Debug)]
struct Table {
    count: usize,
    shift: u32,
    low_bytes: usize,
    buckets: usize,
    index: usize,
    keys: usize,
    values: usize,
    /// Probabilities of the 256 codebook levels of an 8-bit table; empty for 16-bit values.
    codebook: Vec<f64>,
}

impl Table {
    /// `radix_bits` is the file-wide bucket width of versions 1 to 4; a version-5 (`coded`) table
    /// states its own bucket bits and value width instead.
    fn read(
        reader: &mut Reader<'_>,
        key_bits: u32,
        radix_bits: u32,
        coded: bool,
    ) -> io::Result<Self> {
        let count = reader.u64()?;
        let declared_bits = reader.u32()?;
        let low_bytes = reader.u32()? as usize;
        let (radix, value_bits) = if coded {
            (reader.u32()?, reader.u32()?)
        } else {
            (radix_bits.min(key_bits), 16)
        };
        if count > MAX_TABLE_ENTRIES
            || declared_bits != key_bits
            || (coded && !(8..=MAX_TABLE_RADIX_BITS.min(key_bits)).contains(&radix))
            || !matches!(value_bits, 8 | 16)
            || low_bytes != (key_bits - radix).div_ceil(8) as usize
        {
            return Err(invalid("invalid language table shape"));
        }
        let shift = key_bits - radix;
        let codebook = if value_bits == 8 {
            let levels = reader
                .take(CODEBOOK_LEVELS * 2)?
                .chunks_exact(2)
                .map(|raw| u16::from_le_bytes(raw.try_into().unwrap()))
                .collect::<Vec<_>>();
            if levels.windows(2).any(|pair| pair[0] >= pair[1]) {
                return Err(invalid("language codebook is not strictly increasing"));
            }
            levels
                .into_iter()
                .map(|level| (-f64::from(level) / QUANT_SCALE).exp())
                .collect()
        } else {
            Vec::new()
        };
        let count = count as usize;
        let buckets = 1_usize << radix;
        let index = reader.offset;
        reader.take((buckets + 1) * 4)?;
        let keys = reader.offset;
        reader.take(count * low_bytes)?;
        let values = reader.offset;
        reader.take(count * (value_bits / 8) as usize)?;
        let table = Self {
            count,
            shift,
            low_bytes,
            buckets,
            index,
            keys,
            values,
            codebook,
        };
        table.validate(reader.bytes)?;
        Ok(table)
    }

    fn bucket_start(&self, bytes: &[u8], bucket: usize) -> usize {
        let start = self.index + bucket * 4;
        u32::from_le_bytes(bytes[start..start + 4].try_into().unwrap()) as usize
    }

    fn low_key(&self, bytes: &[u8], position: usize) -> u64 {
        let start = self.keys + position * self.low_bytes;
        let mut raw = [0_u8; 8];
        raw[..self.low_bytes].copy_from_slice(&bytes[start..start + self.low_bytes]);
        u64::from_le_bytes(raw)
    }

    fn value(&self, bytes: &[u8], position: usize) -> f64 {
        if !self.codebook.is_empty() {
            return self.codebook[usize::from(bytes[self.values + position])];
        }
        let start = self.values + position * 2;
        let quantized = u16::from_le_bytes(bytes[start..start + 2].try_into().unwrap());
        (-f64::from(quantized) / QUANT_SCALE).exp()
    }

    fn validate(&self, bytes: &[u8]) -> io::Result<()> {
        if self.bucket_start(bytes, 0) != 0 || self.bucket_start(bytes, self.buckets) != self.count
        {
            return Err(invalid("language bucket index does not span its table"));
        }
        let limit = if self.shift == 0 {
            1
        } else {
            1_u64 << self.shift
        };
        let mut previous_end = 0;
        for bucket in 0..self.buckets {
            let end = self.bucket_start(bytes, bucket + 1);
            if end < previous_end || end > self.count {
                return Err(invalid("language bucket index is not monotonic"));
            }
            for position in previous_end..end {
                let key = self.low_key(bytes, position);
                if key >= limit
                    || (position > previous_end && self.low_key(bytes, position - 1) >= key)
                {
                    return Err(invalid("language table keys are not strictly increasing"));
                }
            }
            previous_end = end;
        }
        Ok(())
    }

    fn lookup(&self, bytes: &[u8], key: u64) -> Option<f64> {
        let bucket = (key >> self.shift) as usize;
        if bucket >= self.buckets {
            return None;
        }
        let low = if self.shift == 0 {
            0
        } else {
            key & ((1_u64 << self.shift) - 1)
        };
        let (mut left, mut right) = (
            self.bucket_start(bytes, bucket),
            self.bucket_start(bytes, bucket + 1),
        );
        while left < right {
            let middle = left + (right - left) / 2;
            match self.low_key(bytes, middle).cmp(&low) {
                std::cmp::Ordering::Less => left = middle + 1,
                std::cmp::Ordering::Greater => right = middle,
                std::cmp::Ordering::Equal => return Some(self.value(bytes, middle)),
            }
        }
        None
    }
}

/// Natural-log probability of a text after a context, with an explicit unknown-character flag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TextScore {
    pub log_probability: f64,
    pub unknown_characters: bool,
}

pub(crate) struct CharacterLanguageModel {
    bytes: Mmap,
    _file: File,
    bits: u32,
    order: usize,
    ids: HashMap<char, u16>,
    unigram: Vec<f64>,
    tables: Vec<(Table, Table)>,
    association: Option<Association>,
    pronoun: Option<Pronoun>,
    ranker: Option<crate::decision_ranker::DecisionRanker>,
}

/// Optional version-3 section: pronoun agreement weights, keyed by the 64-bit FNV-1a hash of a
/// feature string (`pronoun_agreement::features`), three quantized weights per feature.
struct Pronoun {
    count: usize,
    keys: usize,
    weights: usize,
    bias: [f64; 3],
}

impl Pronoun {
    fn read(reader: &mut Reader<'_>) -> io::Result<Self> {
        let version = reader.u32()?;
        let count = reader.u32()?;
        let classes = reader.u32()?;
        let reserved = reader.u32()?;
        let mut bias = [0.0; 3];
        for value in &mut bias {
            *value = f64::from(f32::from_le_bytes(reader.take(4)?.try_into().unwrap()));
        }
        if version != PRONOUN_FEATURE_VERSION
            || classes != 3
            || reserved != 0
            || count > MAX_PRONOUN_FEATURES
            || bias
                .iter()
                .any(|value| !value.is_finite() || value.abs() > 64.0)
        {
            return Err(invalid("invalid pronoun section header"));
        }
        let count = count as usize;
        let keys = reader.offset;
        reader.take(count * 8)?;
        let weights = reader.offset;
        reader.take(count * 6)?;
        let section = Self {
            count,
            keys,
            weights,
            bias,
        };
        for position in 1..count {
            if section.key(reader.bytes, position - 1) >= section.key(reader.bytes, position) {
                return Err(invalid("pronoun feature keys are not strictly increasing"));
            }
        }
        Ok(section)
    }

    fn key(&self, bytes: &[u8], position: usize) -> u64 {
        let start = self.keys + position * 8;
        u64::from_le_bytes(bytes[start..start + 8].try_into().unwrap())
    }

    /// Bias plus the weights of every feature present in the table.
    fn logits(&self, bytes: &[u8], keys: impl Iterator<Item = u64>) -> [f64; 3] {
        let mut total = self.bias;
        for key in keys {
            let (mut left, mut right) = (0, self.count);
            while left < right {
                let middle = left + (right - left) / 2;
                match self.key(bytes, middle).cmp(&key) {
                    std::cmp::Ordering::Less => left = middle + 1,
                    std::cmp::Ordering::Greater => right = middle,
                    std::cmp::Ordering::Equal => {
                        let start = self.weights + middle * 6;
                        for (class, value) in total.iter_mut().enumerate() {
                            let at = start + class * 2;
                            let weight = i16::from_le_bytes(bytes[at..at + 2].try_into().unwrap());
                            *value += f64::from(weight) / PRONOUN_WEIGHT_SCALE;
                        }
                        break;
                    }
                }
            }
        }
        total
    }
}

/// Optional version-2 section: preceding-clause cue words for homophone dictionary words.
struct Association {
    targets: HashMap<Box<str>, (usize, usize)>,
    cues: Vec<(usize, usize)>,
    strings: usize,
    features: usize,
}

impl Association {
    fn read(reader: &mut Reader<'_>) -> io::Result<Self> {
        let targets = reader.u32()?;
        let cues = reader.u32()?;
        let features = reader.u32()?;
        let string_bytes = reader.u32()? as usize;
        if targets > MAX_ASSOCIATION_TARGETS
            || cues > MAX_ASSOCIATION_FEATURES
            || features > MAX_ASSOCIATION_FEATURES
        {
            return Err(invalid("language association exceeds bound"));
        }
        let strings = reader.offset;
        let text = |bytes: &[u8], start: usize, length: usize| -> io::Result<String> {
            let raw = bytes
                .get(strings + start..strings + start + length)
                .filter(|_| start + length <= string_bytes && length > 0 && length <= 64)
                .ok_or_else(|| invalid("invalid association string"))?;
            let value =
                std::str::from_utf8(raw).map_err(|_| invalid("invalid association UTF-8"))?;
            if !value.chars().all(han) {
                return Err(invalid("non-Han association word"));
            }
            Ok(value.to_owned())
        };
        reader.take(string_bytes)?;
        let mut cue_rows = Vec::with_capacity(cues as usize);
        for _ in 0..cues {
            let start = reader.u32()? as usize;
            let length = usize::from(u16::from_le_bytes(reader.take(2)?.try_into().unwrap()));
            text(reader.bytes, start, length)?;
            cue_rows.push((start, length));
        }
        let mut target_rows = HashMap::with_capacity(targets as usize);
        let mut covered = 0_usize;
        for _ in 0..targets {
            let start = reader.u32()? as usize;
            let length = usize::from(u16::from_le_bytes(reader.take(2)?.try_into().unwrap()));
            let first = reader.u32()? as usize;
            let count = usize::from(u16::from_le_bytes(reader.take(2)?.try_into().unwrap()));
            let word = text(reader.bytes, start, length)?;
            if count == 0 || first != covered || first + count > features as usize {
                return Err(invalid("invalid association feature range"));
            }
            covered += count;
            if target_rows
                .insert(word.into_boxed_str(), (first, count))
                .is_some()
            {
                return Err(invalid("duplicate association target"));
            }
        }
        if covered != features as usize {
            return Err(invalid("association features are not fully covered"));
        }
        let table = reader.offset;
        for _ in 0..features {
            let cue = reader.u32()? as usize;
            let score = u16::from_le_bytes(reader.take(2)?.try_into().unwrap());
            if cue >= cue_rows.len() || score == 0 {
                return Err(invalid("invalid association feature"));
            }
        }
        Ok(Self {
            targets: target_rows,
            cues: cue_rows,
            strings,
            features: table,
        })
    }

    fn score(&self, bytes: &[u8], word: &str, clause: &str) -> f64 {
        let Some(&(first, count)) = self.targets.get(word) else {
            return 0.0;
        };
        let mut total = 0.0;
        for index in first..first + count {
            let at = self.features + index * 6;
            let cue = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
            let score = u16::from_le_bytes(bytes[at + 4..at + 6].try_into().unwrap());
            let (start, length) = self.cues[cue];
            let raw = &bytes[self.strings + start..self.strings + start + length];
            // Validated as UTF-8 Han text at load.
            if std::str::from_utf8(raw).is_ok_and(|cue| clause.contains(cue)) {
                total += f64::from(score) / ASSOCIATION_SCALE;
            }
        }
        total.min(MAX_ASSOCIATION_SCORE)
    }
}

/// The last clause of an editor context: sentence-final marks end it; at most 24 characters.
pub(crate) fn association_clause(context: &str) -> String {
    let clause = context
        .rsplit(['。', '！', '？', '；', '!', '?', ';', '\n', '\r'])
        .next()
        .unwrap_or("");
    let characters = clause.chars().collect::<Vec<_>>();
    characters[characters
        .len()
        .saturating_sub(ASSOCIATION_CLAUSE_CHARACTERS)..]
        .iter()
        .collect()
}

impl CharacterLanguageModel {
    pub(crate) fn load(path: &Path) -> io::Result<Self> {
        // Deny writes and deletion while the validated package is mapped.
        let file = OpenOptions::new().read(true).share_mode(1).open(path)?;
        if file.metadata()?.len() > MAX_BYTES {
            return Err(invalid("language model exceeds 256 MiB"));
        }
        // SAFETY: the retained handle denies concurrent writes and deletion for this mapping.
        let bytes = unsafe { MmapOptions::new().map(&file)? };
        let (bits, order, ids, unigram, tables, association, pronoun, ranker) = {
            let mut reader = Reader {
                bytes: &bytes,
                offset: 0,
            };
            if reader.take(8)? != MAGIC {
                return Err(invalid("unsupported language model"));
            }
            let version = reader.u32()?;
            if ![
                VERSION,
                VERSION_WITH_ASSOCIATION,
                VERSION_WITH_PRONOUN,
                VERSION_WITH_RANKER,
                VERSION_WITH_CODED_TABLES,
            ]
            .contains(&version)
            {
                return Err(invalid("unsupported language model"));
            }
            let coded = version == VERSION_WITH_CODED_TABLES;
            let bits = reader.u32()?;
            let vocabulary = reader.u32()? as usize;
            let order = reader.u32()? as usize;
            let radix_bits = reader.u32()?;
            let reserved = reader.u32()?;
            if !(12..=15).contains(&bits)
                || !(4..=1 << bits).contains(&vocabulary)
                || !(2..=5).contains(&order)
                || order as u32 * bits > 64
                || (if coded {
                    radix_bits != 0
                } else {
                    !(8..=20).contains(&radix_bits)
                })
                || reserved != 0
            {
                return Err(invalid("invalid language model header"));
            }
            let mut ids = HashMap::with_capacity(vocabulary);
            for index in 0..vocabulary {
                let code = reader.u32()?;
                if index < 3 {
                    if code != index as u32 {
                        return Err(invalid("invalid special language ID"));
                    }
                    continue;
                }
                let character = char::from_u32(code)
                    .filter(|character| han(*character))
                    .ok_or_else(|| invalid("invalid language character"))?;
                if ids.insert(character, index as u16).is_some() {
                    return Err(invalid("duplicate language character"));
                }
            }
            let unigram = reader
                .take(vocabulary * 4)?
                .chunks_exact(4)
                .map(|raw| f64::from(f32::from_le_bytes(raw.try_into().unwrap())))
                .collect::<Vec<_>>();
            if unigram
                .iter()
                .any(|value| !value.is_finite() || *value <= 0.0 || *value > 1.0)
            {
                return Err(invalid("invalid language unigram"));
            }
            let mut tables = Vec::with_capacity(order - 1);
            for level in 2..=order as u32 {
                let events = Table::read(&mut reader, level * bits, radix_bits, coded)?;
                let contexts = Table::read(&mut reader, (level - 1) * bits, radix_bits, coded)?;
                tables.push((events, contexts));
            }
            let association = if version >= VERSION_WITH_ASSOCIATION {
                Some(Association::read(&mut reader)?)
            } else {
                None
            };
            let pronoun = if version >= VERSION_WITH_PRONOUN {
                Some(Pronoun::read(&mut reader)?)
            } else {
                None
            };
            let ranker = if version >= VERSION_WITH_RANKER {
                let (ranker, end) =
                    crate::decision_ranker::DecisionRanker::read(reader.bytes, reader.offset)?;
                reader.offset = end;
                Some(ranker)
            } else {
                None
            };
            if reader.offset != bytes.len() {
                return Err(invalid("unexpected language model trailing bytes"));
            }
            (
                bits,
                order,
                ids,
                unigram,
                tables,
                association,
                pronoun,
                ranker,
            )
        };
        Ok(Self {
            bytes,
            _file: file,
            bits,
            order,
            ids,
            unigram,
            tables,
            association,
            pronoun,
            ranker,
        })
    }

    /// Pronoun agreement logits (他, 她, 它) for hashed features, and the bias alone; `None` when
    /// the model has no pronoun section.
    pub(crate) fn pronoun_logits(
        &self,
        keys: impl Iterator<Item = u64>,
    ) -> Option<([f64; 3], [f64; 3])> {
        self.pronoun
            .as_ref()
            .map(|section| (section.logits(&self.bytes, keys), section.bias))
    }

    /// Sum of quantized cue scores of `word` whose cue words occur in `clause`.
    pub(crate) fn association(&self, word: &str, clause: &str) -> f64 {
        self.association
            .as_ref()
            .map_or(0.0, |table| table.score(&self.bytes, word, clause))
    }

    /// Number of preceding characters that can affect a character probability.
    pub(crate) fn history_characters(&self) -> usize {
        self.order - 1
    }

    fn id(&self, character: char) -> u16 {
        self.ids.get(&character).copied().unwrap_or(UNKNOWN)
    }

    /// The trailing Han run of `context`, BOS-padded. Punctuation starts a new clause, matching
    /// the sentence-span training stream.
    fn history_ids(&self, context: &str) -> Vec<u16> {
        let width = self.history_characters();
        let mut tail = context
            .chars()
            .rev()
            .take_while(|character| han(*character))
            .take(width)
            .map(|character| self.id(character))
            .collect::<Vec<_>>();
        tail.reverse();
        let mut history = vec![BOS; width - tail.len()];
        history.extend(tail);
        history
    }

    fn probability(&self, key: u64, history: usize) -> f64 {
        let mask = (1_u64 << self.bits) - 1;
        let token = (key & mask) as usize;
        let mut value = self.unigram[token];
        for (offset, (events, contexts)) in self.tables.iter().enumerate() {
            let level = offset + 2;
            if history < level - 1 {
                break;
            }
            let width = self.bits * level as u32;
            let full = if width >= 64 {
                key
            } else {
                key & ((1_u64 << width) - 1)
            };
            let observed = events.lookup(&self.bytes, full).unwrap_or(0.0);
            let backoff = contexts
                .lookup(&self.bytes, full >> self.bits)
                .unwrap_or(1.0);
            value = observed + backoff * value;
        }
        value.max(1e-30)
    }

    fn score_ids(&self, history: &[u16], text: &str, cache: &mut HashMap<u64, f64>) -> TextScore {
        let width = self.history_characters();
        let mut window = history[history.len().saturating_sub(width)..].to_vec();
        let mut log_probability = 0.0;
        let mut unknown_characters = text.is_empty();
        for character in text.chars() {
            let token = self.id(character);
            if token == UNKNOWN {
                unknown_characters = true;
                log_probability += UNKNOWN_CHARACTER_LOG_PROBABILITY;
            } else {
                let key = window
                    .iter()
                    .chain(std::iter::once(&token))
                    .fold(0_u64, |key, id| (key << self.bits) | u64::from(*id));
                log_probability += *cache
                    .entry(key)
                    .or_insert_with(|| self.probability(key, window.len()).ln());
            }
            window.push(token);
            if window.len() > width {
                window.remove(0);
            }
        }
        TextScore {
            log_probability,
            unknown_characters,
        }
    }

    /// Score one text after an editor context. Unknown characters receive a fixed floor and set
    /// `unknown_characters`, so callers can refuse language promotions they cannot judge.
    pub(crate) fn score_after(
        &self,
        context: &str,
        text: &str,
        cache: &mut HashMap<u64, f64>,
    ) -> TextScore {
        self.score_ids(&self.history_ids(context), text, cache)
    }

    /// Read by `cnime-language-probe` only.
    #[allow(dead_code)]
    /// Natural-log probability that the sentence ends right after `text`. The training stream
    /// wrote an end token after every sentence span; no decision reads it yet (docs/135, 142).
    pub(crate) fn end_log_probability(&self, context: &str, text: &str) -> f64 {
        /// `<eos>` in train-primary-language-model.py.
        const END: u16 = 2;
        let width = self.history_characters();
        let mut window = self.history_ids(context);
        for character in text.chars() {
            window.push(self.id(character));
            if window.len() > width {
                window.remove(0);
            }
        }
        let key = window
            .iter()
            .chain(std::iter::once(&END))
            .fold(0_u64, |key, id| (key << self.bits) | u64::from(*id));
        self.probability(key, window.len()).ln()
    }

    /// Read by `cnime-language-probe` only.
    #[allow(dead_code)]
    /// For each character of `text` taken on its own (no context, no sentence start): the
    /// longest run of characters ending at it that the training text contained as a sequence.
    /// 1 means only the character itself was seen there; 0 an unknown character.
    pub(crate) fn observed_runs(&self, text: &str) -> Vec<u8> {
        let ids = text
            .chars()
            .map(|character| self.id(character))
            .collect::<Vec<_>>();
        (0..ids.len())
            .map(|end| {
                if ids[end] == UNKNOWN {
                    return 0;
                }
                let mut longest = 1_u8;
                for (offset, (events, _)) in self.tables.iter().enumerate() {
                    let level = offset + 2;
                    if end + 1 < level || ids[end + 1 - level..=end].contains(&UNKNOWN) {
                        break;
                    }
                    let key = ids[end + 1 - level..=end]
                        .iter()
                        .fold(0_u64, |key, id| (key << self.bits) | u64::from(*id));
                    if events.lookup(&self.bytes, key).is_none() {
                        break;
                    }
                    longest = level as u8;
                }
                longest
            })
            .collect()
    }
}

/// Request-local adapter for the dictionary beam. The cache never crosses a request.
pub(crate) struct RequestContinuationScorer<'a> {
    model: &'a CharacterLanguageModel,
    cache: RefCell<HashMap<u64, f64>>,
}

impl<'a> RequestContinuationScorer<'a> {
    pub(crate) fn new(model: &'a CharacterLanguageModel) -> Self {
        Self {
            model,
            cache: RefCell::new(HashMap::new()),
        }
    }

    pub(crate) fn score_after(&self, context: &str, text: &str) -> TextScore {
        self.model
            .score_after(context, text, &mut self.cache.borrow_mut())
    }

    pub(crate) fn association(&self, word: &str, clause: &str) -> f64 {
        self.model.association(word, clause)
    }

    pub(crate) fn pronoun_logits(
        &self,
        keys: impl Iterator<Item = u64>,
    ) -> Option<([f64; 3], [f64; 3])> {
        self.model.pronoun_logits(keys)
    }

    pub(crate) fn has_pronoun_model(&self) -> bool {
        self.model.pronoun.is_some()
    }

    pub(crate) fn decision_ranker(&self) -> Option<&crate::decision_ranker::DecisionRanker> {
        self.model.ranker.as_ref()
    }
}

impl ime_lexicon::ContinuationScorer for RequestContinuationScorer<'_> {
    fn continuation_log_probability(&self, history: &str, text: &str) -> f32 {
        self.score_after(history, text).log_probability as f32
    }

    fn history_characters(&self) -> usize {
        self.model.history_characters()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const BITS: u32 = 13;

    fn key(ids: &[u16]) -> u64 {
        ids.iter()
            .fold(0_u64, |key, id| (key << BITS) | u64::from(*id))
    }

    fn quantize(probability: f64) -> u16 {
        (-probability.ln() * QUANT_SCALE)
            .round()
            .clamp(0.0, 65535.0) as u16
    }

    /// Layout of a version-5 table: its bucket bits and, for 8-bit values, the codebook levels.
    #[derive(Clone, Copy)]
    struct Coded<'a> {
        radix: u32,
        codebook: Option<&'a [u16]>,
    }

    fn table(bytes: &mut Vec<u8>, key_bits: u32, entries: &[(u64, f64)]) {
        coded_table(bytes, key_bits, None, entries);
    }

    fn coded_table(
        bytes: &mut Vec<u8>,
        key_bits: u32,
        coded: Option<Coded<'_>>,
        entries: &[(u64, f64)],
    ) {
        let radix = coded.map_or(16, |coded| coded.radix).min(key_bits);
        let codebook = coded.and_then(|coded| coded.codebook);
        let shift = key_bits - radix;
        let low_bytes = shift.div_ceil(8) as usize;
        bytes.extend((entries.len() as u64).to_le_bytes());
        bytes.extend(key_bits.to_le_bytes());
        bytes.extend((low_bytes as u32).to_le_bytes());
        if coded.is_some() {
            bytes.extend(radix.to_le_bytes());
            bytes.extend(if codebook.is_some() { 8_u32 } else { 16 }.to_le_bytes());
        }
        for level in codebook.unwrap_or_default() {
            bytes.extend(level.to_le_bytes());
        }
        for bucket in 0..=(1_u64 << radix) {
            let start = entries
                .iter()
                .filter(|(key, _)| (key >> shift) < bucket)
                .count() as u32;
            bytes.extend(start.to_le_bytes());
        }
        for (key, _) in entries {
            let low = if shift == 0 {
                0
            } else {
                key & ((1 << shift) - 1)
            };
            bytes.extend(&low.to_le_bytes()[..low_bytes]);
        }
        for (_, value) in entries {
            let quantized = quantize(*value);
            match codebook {
                // The nearest level, as the converter assigns it.
                Some(levels) => bytes.push(
                    (0..levels.len())
                        .min_by_key(|&level| levels[level].abs_diff(quantized))
                        .unwrap() as u8,
                ),
                None => bytes.extend(quantized.to_le_bytes()),
            }
        }
    }

    /// Vocabulary: 甲=3 乙=4 丙=5. Bigram 甲乙 is strong; trigram 甲乙丙 is observed.
    pub(crate) fn fixture() -> Vec<u8> {
        coded_fixture(None)
    }

    /// `fixture()` with every table in the version-5 layout `coded`; the header still says
    /// version 1 until `coded_model` appends the sections that version 5 requires.
    fn coded_fixture(coded: Option<Coded<'_>>) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        let radix = if coded.is_some() { 0 } else { 16 };
        for value in [VERSION, BITS, 6, 3, radix, 0] {
            bytes.extend(value.to_le_bytes());
        }
        for code in [0_u32, 1, 2, '甲' as u32, '乙' as u32, '丙' as u32] {
            bytes.extend(code.to_le_bytes());
        }
        for probability in [0.01_f32, 0.01, 0.08, 0.3, 0.3, 0.3] {
            bytes.extend(probability.to_le_bytes());
        }
        coded_table(&mut bytes, 2 * BITS, coded, &[(key(&[3, 4]), 6.0 / 8.0)]);
        coded_table(&mut bytes, BITS, coded, &[(3, 2.0 / 8.0)]);
        coded_table(&mut bytes, 3 * BITS, coded, &[(key(&[3, 4, 5]), 0.5)]);
        coded_table(&mut bytes, 2 * BITS, coded, &[(key(&[3, 4]), 0.5)]);
        bytes
    }

    /// A bigram model over `characters` with uniform unigrams. Each `(pair, probability)` sets
    /// the observed mass of the second character after the first; the rest backs off.
    pub(crate) fn bigram_fixture(characters: &str, pairs: &[(&str, f64)]) -> Vec<u8> {
        let characters = characters.chars().collect::<Vec<_>>();
        let id = |character: char| {
            3 + characters
                .iter()
                .position(|candidate| *candidate == character)
                .expect("fixture character") as u16
        };
        let mut bytes = MAGIC.to_vec();
        let vocabulary = 3 + characters.len() as u32;
        for value in [VERSION, BITS, vocabulary, 2, 16, 0] {
            bytes.extend(value.to_le_bytes());
        }
        for code in [0_u32, 1, 2]
            .into_iter()
            .chain(characters.iter().map(|character| *character as u32))
        {
            bytes.extend(code.to_le_bytes());
        }
        let uniform = 1.0 / vocabulary as f32;
        for _ in 0..vocabulary {
            bytes.extend(uniform.to_le_bytes());
        }
        let mut events = pairs
            .iter()
            .map(|(pair, probability)| {
                let mut pair = pair.chars();
                let (left, right) = (pair.next().unwrap(), pair.next().unwrap());
                (key(&[id(left), id(right)]), *probability)
            })
            .collect::<Vec<_>>();
        events.sort_by_key(|(key, _)| *key);
        let mut contexts = Vec::<(u64, f64)>::new();
        for (key, probability) in &events {
            let context = key >> BITS;
            match contexts.last_mut() {
                Some((last, mass)) if *last == context => *mass -= probability,
                _ => contexts.push((context, 1.0 - probability)),
            }
        }
        for (_, mass) in &mut contexts {
            *mass = mass.max(1e-6);
        }
        table(&mut bytes, 2 * BITS, &events);
        table(&mut bytes, BITS, &contexts);
        bytes
    }

    /// Convert a version-1 fixture into version 2 with an association section.
    pub(crate) fn with_association(
        mut bytes: Vec<u8>,
        entries: &[(&str, &[(&str, f64)])],
    ) -> Vec<u8> {
        bytes[8..12].copy_from_slice(&VERSION_WITH_ASSOCIATION.to_le_bytes());
        let mut strings = Vec::<u8>::new();
        let intern = |text: &str, strings: &mut Vec<u8>| {
            let start = strings.len() as u32;
            strings.extend(text.as_bytes());
            (start, text.len() as u16)
        };
        let mut cues = entries
            .iter()
            .flat_map(|(_, rows)| rows.iter().map(|(cue, _)| *cue))
            .collect::<Vec<_>>();
        cues.sort_unstable();
        cues.dedup();
        let cue_rows = cues
            .iter()
            .map(|cue| intern(cue, &mut strings))
            .collect::<Vec<_>>();
        let mut targets = entries.to_vec();
        targets.sort_by_key(|(word, _)| word.as_bytes().to_vec());
        let mut target_rows = Vec::new();
        let mut features = Vec::new();
        for (word, rows) in &targets {
            let (start, length) = intern(word, &mut strings);
            target_rows.push((start, length, features.len() as u32, rows.len() as u16));
            for (cue, score) in rows.iter() {
                let id = cues.iter().position(|item| item == cue).unwrap() as u32;
                features.push((id, (score * ASSOCIATION_SCALE).round() as u16));
            }
        }
        for value in [targets.len(), cues.len(), features.len(), strings.len()] {
            bytes.extend((value as u32).to_le_bytes());
        }
        bytes.extend(&strings);
        for (start, length) in cue_rows {
            bytes.extend(start.to_le_bytes());
            bytes.extend(length.to_le_bytes());
        }
        for (start, length, first, count) in target_rows {
            bytes.extend(start.to_le_bytes());
            bytes.extend(length.to_le_bytes());
            bytes.extend(first.to_le_bytes());
            bytes.extend(count.to_le_bytes());
        }
        for (cue, score) in features {
            bytes.extend(cue.to_le_bytes());
            bytes.extend(score.to_le_bytes());
        }
        bytes
    }

    /// Convert a version-2 fixture into version 3 with a pronoun section: `features` are feature
    /// strings with their (他, 她, 它) weights.
    pub(crate) fn with_pronoun(
        mut bytes: Vec<u8>,
        bias: [f32; 3],
        features: &[(&str, [f64; 3])],
    ) -> Vec<u8> {
        bytes[8..12].copy_from_slice(&VERSION_WITH_PRONOUN.to_le_bytes());
        let mut rows = features
            .iter()
            .map(|(name, weights)| {
                (
                    crate::pronoun_agreement::feature_hash(name),
                    weights.map(|weight| (weight * PRONOUN_WEIGHT_SCALE).round() as i16),
                )
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|(key, _)| *key);
        for value in [PRONOUN_FEATURE_VERSION, rows.len() as u32, 3, 0] {
            bytes.extend(value.to_le_bytes());
        }
        for value in bias {
            bytes.extend(value.to_le_bytes());
        }
        for (key, _) in &rows {
            bytes.extend(key.to_le_bytes());
        }
        for (_, weights) in &rows {
            for weight in weights {
                bytes.extend(weight.to_le_bytes());
            }
        }
        bytes
    }

    #[test]
    fn pronoun_section_loads_after_the_association_and_fails_closed() {
        let base = with_association(bigram_fixture("他她它", &[]), &[]);
        let bytes = with_pronoun(
            base.clone(),
            [0.5, -0.5, -1.0],
            &[("a1:怀", [-1.0, 1.5, -0.5]), ("pn:她", [-2.0, 2.0, 0.0])],
        );
        with_file(&bytes, |path| {
            let model = CharacterLanguageModel::load(path).unwrap();
            let keys = ["a1:怀", "missing"]
                .map(crate::pronoun_agreement::feature_hash)
                .into_iter();
            let (logits, bias) = model.pronoun_logits(keys).unwrap();
            assert_eq!(bias, [0.5, -0.5, -1.0]);
            assert!((logits[0] + 0.5).abs() < 1e-9 && (logits[1] - 1.0).abs() < 1e-9);
            assert!((logits[2] + 1.5).abs() < 1e-9);
        });
        with_file(&base, |path| {
            let model = CharacterLanguageModel::load(path).unwrap();
            assert!(model.pronoun_logits(std::iter::empty()).is_none());
        });
        // Unsorted keys, a wrong class count or a truncated table are rejected.
        let mut unsorted = bytes.clone();
        let keys = base.len() + 28;
        let (first, second) = (
            unsorted[keys..keys + 8].to_vec(),
            unsorted[keys + 8..keys + 16].to_vec(),
        );
        unsorted[keys..keys + 8].copy_from_slice(&second);
        unsorted[keys + 8..keys + 16].copy_from_slice(&first);
        let mut classes = bytes.clone();
        classes[base.len() + 8..base.len() + 12].copy_from_slice(&4_u32.to_le_bytes());
        let truncated = bytes[..bytes.len() - 1].to_vec();
        for broken in [unsorted, classes, truncated] {
            with_file(&broken, |path| {
                assert!(CharacterLanguageModel::load(path).is_err());
            });
        }
    }

    /// Convert a version-3 fixture into version 4 with a decision ranker section.
    pub(crate) fn with_ranker(mut bytes: Vec<u8>, section: &[u8]) -> Vec<u8> {
        bytes[8..12].copy_from_slice(&VERSION_WITH_RANKER.to_le_bytes());
        bytes.extend(section);
        bytes
    }

    #[test]
    fn ranker_section_loads_after_the_pronoun_section_and_fails_closed() {
        use crate::decision_ranker::{FEATURES, Mode, tests::Spec, tests::section};
        let pronoun = with_pronoun(
            with_association(bigram_fixture("他她它", &[]), &[]),
            [0.0; 3],
            &[],
        );
        let bytes = with_ranker(
            pronoun.clone(),
            &section(&[Spec::Logit(0, (1.0, 1.0), 0.0, vec![0.0; FEATURES])]),
        );
        with_file(&bytes, |path| {
            let model = CharacterLanguageModel::load(path).unwrap();
            let scorer = RequestContinuationScorer::new(&model);
            let ranker = scorer.decision_ranker().unwrap();
            assert!(ranker.model(Mode::Base).is_some() && ranker.model(Mode::Enhanced).is_none());
            assert!(scorer.has_pronoun_model());
        });
        with_file(&pronoun, |path| {
            let model = CharacterLanguageModel::load(path).unwrap();
            assert!(
                RequestContinuationScorer::new(&model)
                    .decision_ranker()
                    .is_none()
            );
        });
        for broken in [
            bytes[..bytes.len() - 1].to_vec(),
            [bytes.as_slice(), &[0]].concat(),
        ] {
            with_file(&broken, |path| {
                assert!(CharacterLanguageModel::load(path).is_err());
            });
        }
    }

    /// `coded_fixture(coded)` with the sections of version 4 (empty association and pronoun
    /// tables, a base-mode ranker); version 5 when `coded`, else version 4.
    fn coded_model(coded: Option<Coded<'_>>) -> Vec<u8> {
        use crate::decision_ranker::{FEATURES, tests::Spec, tests::section};
        let mut bytes = with_ranker(
            with_pronoun(with_association(coded_fixture(coded), &[]), [0.0; 3], &[]),
            &section(&[Spec::Logit(0, (1.0, 1.0), 0.0, vec![0.0; FEATURES])]),
        );
        if coded.is_some() {
            bytes[8..12].copy_from_slice(&VERSION_WITH_CODED_TABLES.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn coded_tables_read_their_levels_and_fail_closed() {
        let texts = [
            ("", "甲乙丙"),
            ("甲", "乙"),
            ("甲乙", "丙"),
            ("乙", "甲"),
            ("", "丙甲"),
        ];
        let scores = |bytes: &[u8]| {
            with_file(bytes, |path| {
                let model = CharacterLanguageModel::load(path).unwrap();
                assert!(RequestContinuationScorer::new(&model).decision_ranker().is_some());
                let mut cache = HashMap::new();
                texts.map(|(context, text)| {
                    model
                        .score_after(context, text, &mut cache)
                        .log_probability
                })
            })
        };
        let plain = scores(&coded_model(None));
        // Other bucket bits with 16-bit values, and 8-bit codes into a codebook that holds every
        // stored value, read exactly the same probabilities.
        let wide = Coded {
            radix: 8,
            codebook: None,
        };
        assert_eq!(scores(&coded_model(Some(wide))), plain);
        let mut exact = [0.75, 0.25, 0.5].map(quantize).to_vec();
        exact.extend(2000..2253);
        exact.sort_unstable();
        let exact = Coded {
            radix: 20,
            codebook: Some(&exact),
        };
        assert_eq!(scores(&coded_model(Some(exact))), plain);
        // A coarse codebook moves every value to its nearest level.
        let levels = (0..256_u16).map(|level| level * 64).collect::<Vec<_>>();
        let coarse = coded_model(Some(Coded {
            radix: 16,
            codebook: Some(&levels),
        }));
        let rounded = scores(&coarse);
        assert_ne!(rounded, plain);
        assert!(rounded.iter().zip(plain).all(|(a, b)| (a - b).abs() < 0.2));
        // First table: header 32, characters and unigrams 48, then count, key bits, low bytes,
        // bucket bits, value bits and the codebook.
        let table = 80;
        let mut unsorted = coarse.clone();
        unsorted.copy_within(table + 24..table + 26, table + 26);
        let mut header_radix = coarse.clone();
        header_radix[24..28].copy_from_slice(&16_u32.to_le_bytes());
        let mut narrow = coarse.clone();
        narrow[table + 16..table + 20].copy_from_slice(&7_u32.to_le_bytes());
        let mut width = coarse.clone();
        width[table + 20..table + 24].copy_from_slice(&12_u32.to_le_bytes());
        let mut no_ranker = with_pronoun(
            with_association(coded_fixture(Some(wide)), &[]),
            [0.0; 3],
            &[],
        );
        no_ranker[8..12].copy_from_slice(&VERSION_WITH_CODED_TABLES.to_le_bytes());
        for broken in [
            unsorted,
            header_radix,
            narrow,
            width,
            no_ranker,
            coarse[..coarse.len() - 1].to_vec(),
            [coarse.as_slice(), &[0]].concat(),
        ] {
            with_file(&broken, |path| {
                assert!(CharacterLanguageModel::load(path).is_err());
            });
        }
    }

    #[test]
    fn association_section_scores_cues_in_the_last_clause_only() {
        let bytes = with_association(
            fixture(),
            &[
                ("线程", &[("死锁", 3.5), ("程序", 2.25)]),
                ("县城", &[("乡镇", 4.0)]),
            ],
        );
        with_file(&bytes, |path| {
            let model = CharacterLanguageModel::load(path).unwrap();
            let clause = association_clause("程序发生了死锁，需要检查后台");
            assert!((model.association("线程", &clause) - 5.75).abs() < 0.01);
            assert_eq!(model.association("县城", &clause), 0.0);
            assert_eq!(
                model.association("线程", &association_clause("程序死锁。检查后台")),
                0.0
            );
            assert_eq!(model.association("未知", &clause), 0.0);
            // The language tables are unchanged by the trailing section.
            let mut cache = HashMap::new();
            assert!(model.score_after("甲", "乙", &mut cache).log_probability < 0.0);
        });
        let mut duplicate = with_association(fixture(), &[("线程", &[("死锁", 1.0)])]);
        // Truncating the feature table must fail closed.
        duplicate.truncate(duplicate.len() - 1);
        with_file(&duplicate, |path| {
            assert!(CharacterLanguageModel::load(path).is_err());
        });
    }

    pub(crate) fn with_file<T>(bytes: &[u8], action: impl FnOnce(&Path) -> T) -> T {
        // Parallel tests of one process can read the same clock value; the counter keeps their
        // files apart.
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "cnime-primary-language-{}-{nonce}-{sequence}.bin",
            std::process::id()
        ));
        std::fs::write(&path, bytes).unwrap();
        let result = action(&path);
        std::fs::remove_file(path).unwrap();
        result
    }

    #[test]
    fn interpolated_scores_follow_context_and_compose_over_prefixes() {
        with_file(&fixture(), |path| {
            let model = CharacterLanguageModel::load(path).unwrap();
            let mut cache = HashMap::new();
            let pair = model.score_after("甲", "乙", &mut cache);
            let expected = (6.0_f64 / 8.0 + 2.0 / 8.0 * 0.3).ln();
            assert!((pair.log_probability - expected).abs() < 1e-3);
            let whole = model.score_after("", "甲乙丙", &mut cache).log_probability;
            let split = model.score_after("", "甲", &mut cache).log_probability
                + model.score_after("甲", "乙", &mut cache).log_probability
                + model.score_after("甲乙", "丙", &mut cache).log_probability;
            assert!((whole - split).abs() < 1e-9);
            // A trailing punctuation mark ends the usable context like a sentence boundary.
            assert_eq!(
                model.score_after("甲，", "乙", &mut cache),
                model.score_after("", "乙", &mut cache)
            );
            let unknown = model.score_after("", "丁", &mut cache);
            assert!(unknown.unknown_characters);
            assert_eq!(unknown.log_probability, UNKNOWN_CHARACTER_LOG_PROBABILITY);
        });
    }

    #[test]
    fn malformed_or_truncated_models_fail_closed() {
        let mut magic = fixture();
        magic[0] = b'X';
        let mut order = fixture();
        order[20..24].copy_from_slice(&9_u32.to_le_bytes());
        let mut unsorted = fixture();
        // Corrupt the bigram bucket index so it no longer spans the table.
        let index = 8 + 24 + 6 * 4 + 6 * 4 + 16;
        unsorted[index..index + 4].copy_from_slice(&1_u32.to_le_bytes());
        let mut truncated = fixture();
        truncated.pop();
        let mut trailing = fixture();
        trailing.push(0);
        for bytes in [magic, order, unsorted, truncated, trailing] {
            with_file(&bytes, |path| {
                assert!(CharacterLanguageModel::load(path).is_err());
            });
        }
    }
}
