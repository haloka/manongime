use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use ime_pinyin::{MAX_SYLLABLES, normalize_reading};

use crate::{LayeredSourceEntry, LexiconLayerRole, SourceEntry, stable_candidate_id};

pub const FORMAT_VERSION: u32 = 3;
pub const LEGACY_FORMAT_VERSION: u32 = 2;
/// Version 4 stores the same keys, terms, weights and roles in narrower records (docs/127). The
/// stable ID, always the hash of term and pinyin, is recomputed instead of stored, the zero
/// reserved field is gone, and a key's entry count is the distance to the next key's first entry.
pub const COMPACT_FORMAT_VERSION: u32 = 4;
// LEX-XL keeps the compact mmap layout and u32-relative blob offsets.  V3 uses
// the former u16 entry-reserved field for a correction-evidence role.  One
// GiB is an admission ceiling, not a promotion target: release gates still
// measure the actual mapped bytes, process memory, and lookup latency.
pub const MAX_FILE_BYTES: usize = 1024 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 12_000_000;
pub const MAX_KEYS: usize = 8_000_000;
pub const MAX_SYLLABLE_TABLE: usize = 2_048;
pub const MAX_KEY_BYTES: usize = 256;
pub const MAX_TERM_BYTES: usize = 1_024;
pub const MAX_TERM_UTF16: usize = 128;

const MAGIC_V2: &[u8; 8] = b"CNIMELX2";
const MAGIC_V3: &[u8; 8] = b"CNIMELX3";
const MAGIC_V4: &[u8; 8] = b"CNIMELX4";
const HEADER_LEN: usize = 80;
const SYLLABLE_RECORD_LEN: usize = 8;
const KEY_RECORD_LEN: usize = 16;
const ENTRY_RECORD_LEN: usize = 24;
const COMPACT_KEY_RECORD_LEN: usize = 12;
const COMPACT_ENTRY_RECORD_LEN: usize = 12;
const CRC_TABLE: [u32; 256] = crc_table();

#[derive(Clone, Copy, Debug)]
pub(crate) struct Metadata {
    pub format_version: u32,
    pub file_bytes: usize,
    pub entry_count: usize,
    pub key_count: usize,
    pub syllable_count: usize,
    pub max_key_syllables: usize,
    pub key_table_offset: usize,
    pub entry_table_offset: usize,
    pub blob_offset: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct KeyRecord {
    pub key_offset: usize,
    pub key_length: usize,
    pub syllable_count: usize,
    pub first_entry: usize,
    pub entry_count: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct EntryRecord {
    pub term_offset: usize,
    pub term_length: usize,
    pub weight: f32,
    pub trusted_for_correction: bool,
}

pub(crate) struct Validation {
    pub metadata: Metadata,
    pub syllables: Vec<String>,
}

pub(crate) fn validate(data: &[u8]) -> io::Result<Validation> {
    if data.len() < HEADER_LEN {
        return Err(invalid("lexicon file is shorter than the v2 header"));
    }
    if data.len() > MAX_FILE_BYTES {
        return Err(invalid(format!(
            "lexicon file size {} exceeds limit {MAX_FILE_BYTES}",
            data.len()
        )));
    }
    let version = read_u32(data, 8)?;
    let expected_magic = match version {
        LEGACY_FORMAT_VERSION => MAGIC_V2,
        FORMAT_VERSION => MAGIC_V3,
        COMPACT_FORMAT_VERSION => MAGIC_V4,
        _ => {
            return Err(invalid(format!("unsupported lexicon version {version}")));
        }
    };
    if &data[..expected_magic.len()] != expected_magic {
        return Err(invalid("lexicon magic does not match its format version"));
    }
    let (key_record_length, entry_record_length) = if version == COMPACT_FORMAT_VERSION {
        (COMPACT_KEY_RECORD_LEN, COMPACT_ENTRY_RECORD_LEN)
    } else {
        (KEY_RECORD_LEN, ENTRY_RECORD_LEN)
    };
    if usize_from_u32(read_u32(data, 12)?)? != HEADER_LEN {
        return Err(invalid("lexicon header length is not canonical"));
    }
    let file_bytes = usize_from_u64(read_u64(data, 16)?)?;
    if file_bytes != data.len() {
        return Err(invalid(format!(
            "lexicon file length mismatch: header {file_bytes}, actual {}",
            data.len()
        )));
    }
    let entry_count = usize_from_u32(read_u32(data, 28)?)?;
    let key_count = usize_from_u32(read_u32(data, 32)?)?;
    let syllable_count = usize_from_u32(read_u32(data, 36)?)?;
    let max_key_syllables = usize_from_u32(read_u32(data, 40)?)?;
    if read_u32(data, 44)? != 0 {
        return Err(invalid("lexicon reserved header field is non-zero"));
    }
    if entry_count == 0 || entry_count > MAX_ENTRIES {
        return Err(invalid(format!(
            "entry count {entry_count} is outside 1..={MAX_ENTRIES}"
        )));
    }
    if key_count == 0 || key_count > MAX_KEYS {
        return Err(invalid(format!(
            "key count {key_count} is outside 1..={MAX_KEYS}"
        )));
    }
    if syllable_count == 0 || syllable_count > MAX_SYLLABLE_TABLE {
        return Err(invalid(format!(
            "syllable count {syllable_count} is outside 1..={MAX_SYLLABLE_TABLE}"
        )));
    }
    if max_key_syllables == 0 || max_key_syllables > MAX_SYLLABLES {
        return Err(invalid(format!(
            "maximum key syllables {max_key_syllables} is outside 1..={MAX_SYLLABLES}"
        )));
    }

    let syllable_table_offset = usize_from_u64(read_u64(data, 48)?)?;
    let key_table_offset = usize_from_u64(read_u64(data, 56)?)?;
    let entry_table_offset = usize_from_u64(read_u64(data, 64)?)?;
    let blob_offset = usize_from_u64(read_u64(data, 72)?)?;
    let expected_key_offset = checked_table_end(
        syllable_table_offset,
        syllable_count,
        SYLLABLE_RECORD_LEN,
        "syllable table",
    )?;
    let expected_entry_offset =
        checked_table_end(key_table_offset, key_count, key_record_length, "key table")?;
    let expected_blob_offset = checked_table_end(
        entry_table_offset,
        entry_count,
        entry_record_length,
        "entry table",
    )?;
    if syllable_table_offset != HEADER_LEN
        || key_table_offset != expected_key_offset
        || entry_table_offset != expected_entry_offset
        || blob_offset != expected_blob_offset
        || blob_offset > data.len()
    {
        return Err(invalid("lexicon section offsets are not canonical"));
    }
    let expected_crc = read_u32(data, 24)?;
    let actual_crc = crc32(&data[HEADER_LEN..]);
    if actual_crc != expected_crc {
        return Err(invalid(format!(
            "payload checksum mismatch: expected {expected_crc:08x}, actual {actual_crc:08x}"
        )));
    }

    let metadata = Metadata {
        format_version: version,
        file_bytes,
        entry_count,
        key_count,
        syllable_count,
        max_key_syllables,
        key_table_offset,
        entry_table_offset,
        blob_offset,
    };
    let mut syllables = Vec::with_capacity(syllable_count);
    for index in 0..syllable_count {
        let offset = record_offset(
            syllable_table_offset,
            index,
            SYLLABLE_RECORD_LEN,
            data.len(),
        )?;
        let relative = usize_from_u32(read_u32(data, offset)?)?;
        let length = usize::from(read_u16(data, offset + 4)?);
        if read_u16(data, offset + 6)? != 0 {
            return Err(invalid("syllable record reserved field is non-zero"));
        }
        let syllable = blob_string(data, &metadata, relative, length)?;
        let parsed = normalize_reading(syllable).map_err(pinyin_invalid)?;
        if parsed.len() != 1 || parsed[0] != syllable {
            return Err(invalid(format!(
                "non-canonical syllable table value: {syllable}"
            )));
        }
        if syllables
            .last()
            .is_some_and(|previous: &String| previous.as_str() >= syllable)
        {
            return Err(invalid("syllable table is not strictly sorted"));
        }
        syllables.push(syllable.to_owned());
    }

    let mut previous_key: Option<&str> = None;
    let mut expected_first_entry = 0_usize;
    let mut observed_max_syllables = 0_usize;
    for key_index in 0..key_count {
        let key_record = key_record(data, &metadata, key_index)?;
        if key_record.entry_count == 0 {
            return Err(invalid("key record has no entries"));
        }
        if key_record.first_entry != expected_first_entry {
            return Err(invalid("key entry ranges are not contiguous"));
        }
        let entry_end = key_record
            .first_entry
            .checked_add(key_record.entry_count)
            .ok_or_else(|| invalid("key entry range overflow"))?;
        if entry_end > entry_count {
            return Err(invalid("key entry range exceeds entry table"));
        }
        expected_first_entry = entry_end;
        let key = key_text(data, &metadata, key_record)?;
        if key.len() > MAX_KEY_BYTES {
            return Err(invalid("pinyin key exceeds size limit"));
        }
        let parsed = normalize_reading(key).map_err(pinyin_invalid)?;
        if parsed.join(" ") != key || parsed.len() != key_record.syllable_count {
            return Err(invalid(format!("non-canonical pinyin key: {key}")));
        }
        observed_max_syllables = observed_max_syllables.max(parsed.len());
        if previous_key.is_some_and(|previous| previous >= key) {
            return Err(invalid("pinyin key table is not strictly sorted"));
        }

        let mut previous_candidate: Option<(f32, &str)> = None;
        for entry_index in key_record.first_entry..entry_end {
            let record = entry_record(data, &metadata, entry_index)?;
            if !record.weight.is_finite() || record.weight < 0.0 {
                return Err(invalid("entry contains a non-finite or negative weight"));
            }
            let term = entry_term(data, &metadata, record)?;
            validate_term(term)?;
            if let Some(stored) = stored_stable_id(data, &metadata, entry_index)?
                && stored != stable_candidate_id(term, key)
            {
                return Err(invalid("entry stable ID does not match term and pinyin"));
            }
            if let Some((previous_weight, previous_term)) = previous_candidate.as_ref()
                && candidate_order(*previous_weight, previous_term, record.weight, term)
                    == Ordering::Greater
            {
                return Err(invalid("entries within a key are not canonically sorted"));
            }
            previous_candidate = Some((record.weight, term));
        }
        previous_key = Some(key);
    }
    if expected_first_entry != entry_count || observed_max_syllables != max_key_syllables {
        return Err(invalid(
            "lexicon key ranges or maximum syllable count do not match the header",
        ));
    }
    Ok(Validation {
        metadata,
        syllables,
    })
}

pub(crate) fn encode(entries: &[SourceEntry]) -> io::Result<Vec<u8>> {
    encode_impl(
        entries
            .iter()
            .map(|entry| (entry, LexiconLayerRole::Trusted)),
        entries.len(),
    )
}

pub(crate) fn encode_layered(entries: &[LayeredSourceEntry]) -> io::Result<Vec<u8>> {
    encode_impl(
        entries.iter().map(|value| (&value.entry, value.role)),
        entries.len(),
    )
}

fn encode_impl<'a>(
    entries: impl IntoIterator<Item = (&'a SourceEntry, LexiconLayerRole)>,
    source_entry_count: usize,
) -> io::Result<Vec<u8>> {
    if source_entry_count == 0 {
        return Err(invalid("cannot compile an empty lexicon"));
    }
    if source_entry_count > MAX_ENTRIES {
        return Err(invalid(format!(
            "source entry count {} exceeds limit {MAX_ENTRIES}",
            source_entry_count
        )));
    }

    let mut merged = BTreeMap::<(String, String), (f32, bool)>::new();
    for (entry, role) in entries {
        validate_term(&entry.term)?;
        if !entry.weight.is_finite() || entry.weight < 0.0 {
            return Err(invalid(
                "source entry weight must be finite and non-negative",
            ));
        }
        let reading = normalize_reading(&entry.pinyin)
            .map_err(pinyin_invalid)?
            .join(" ");
        if reading.len() > MAX_KEY_BYTES {
            return Err(invalid("source pinyin key exceeds size limit"));
        }
        merged
            .entry((reading, entry.term.clone()))
            .and_modify(|(weight, trusted)| {
                match (*trusted, role.is_trusted()) {
                    // Frequencies are comparable only inside the same trust tier. A recall-only
                    // specialty dictionary must not overwrite a primary-dictionary frequency for
                    // the same term and reading.
                    (true, true) | (false, false) => *weight = weight.max(entry.weight),
                    (true, false) => {}
                    (false, true) => {
                        *weight = entry.weight;
                        *trusted = true;
                    }
                }
            })
            .or_insert((entry.weight, role.is_trusted()));
    }
    if merged.len() > MAX_ENTRIES {
        return Err(invalid(format!(
            "compiled entry count {} exceeds limit {MAX_ENTRIES}",
            merged.len()
        )));
    }

    let mut groups = BTreeMap::<String, Vec<(String, f32, u64, bool)>>::new();
    let mut syllables = BTreeSet::<String>::new();
    let mut stable_ids = HashMap::<u64, (String, String)>::new();
    let mut max_key_syllables = 0_usize;
    for ((reading, term), (weight, trusted)) in merged {
        let reading_syllables = normalize_reading(&reading).map_err(pinyin_invalid)?;
        max_key_syllables = max_key_syllables.max(reading_syllables.len());
        syllables.extend(reading_syllables);
        let stable_id = stable_candidate_id(&term, &reading);
        if let Some((previous_term, previous_reading)) =
            stable_ids.insert(stable_id, (term.clone(), reading.clone()))
            && (previous_term != term || previous_reading != reading)
        {
            return Err(invalid(format!(
                "stable candidate ID collision between {previous_term}/{previous_reading} and {term}/{reading}"
            )));
        }
        groups
            .entry(reading)
            .or_default()
            .push((term, weight, stable_id, trusted));
    }
    if groups.len() > MAX_KEYS || syllables.len() > MAX_SYLLABLE_TABLE {
        return Err(invalid(
            "compiled key or syllable count exceeds format limits",
        ));
    }
    for values in groups.values_mut() {
        values.sort_by(|left, right| candidate_order(left.1, &left.0, right.1, &right.0));
    }

    let syllable_count = syllables.len();
    let key_count = groups.len();
    let entry_count = groups.values().map(Vec::len).sum::<usize>();
    let syllable_table_offset = HEADER_LEN;
    let key_table_offset = checked_table_end(
        syllable_table_offset,
        syllable_count,
        SYLLABLE_RECORD_LEN,
        "syllable table",
    )?;
    let entry_table_offset =
        checked_table_end(key_table_offset, key_count, KEY_RECORD_LEN, "key table")?;
    let blob_offset = checked_table_end(
        entry_table_offset,
        entry_count,
        ENTRY_RECORD_LEN,
        "entry table",
    )?;
    if blob_offset > MAX_FILE_BYTES {
        return Err(invalid("lexicon fixed tables exceed the file-size limit"));
    }
    let mut output = vec![0_u8; blob_offset];

    for (index, syllable) in syllables.iter().enumerate() {
        let relative = append_blob(&mut output, blob_offset, syllable.as_bytes())?;
        let record = syllable_table_offset + index * SYLLABLE_RECORD_LEN;
        put_u32(
            &mut output,
            record,
            u32_from_usize(relative, "syllable offset")?,
        );
        put_u16(
            &mut output,
            record + 4,
            u16_from_usize(syllable.len(), "syllable length")?,
        );
    }

    let mut first_entry = 0_usize;
    for (key_index, (key, values)) in groups.iter().enumerate() {
        let key_relative = append_blob(&mut output, blob_offset, key.as_bytes())?;
        let key_record_offset = key_table_offset + key_index * KEY_RECORD_LEN;
        put_u32(
            &mut output,
            key_record_offset,
            u32_from_usize(key_relative, "key offset")?,
        );
        put_u16(
            &mut output,
            key_record_offset + 4,
            u16_from_usize(key.len(), "key length")?,
        );
        put_u16(
            &mut output,
            key_record_offset + 6,
            u16_from_usize(key.split_ascii_whitespace().count(), "key syllable count")?,
        );
        put_u32(
            &mut output,
            key_record_offset + 8,
            u32_from_usize(first_entry, "first entry")?,
        );
        put_u32(
            &mut output,
            key_record_offset + 12,
            u32_from_usize(values.len(), "key entry count")?,
        );

        for (term, weight, stable_id, trusted) in values {
            let term_relative = append_blob(&mut output, blob_offset, term.as_bytes())?;
            let entry_offset = entry_table_offset + first_entry * ENTRY_RECORD_LEN;
            put_u64(&mut output, entry_offset, *stable_id);
            put_u32(
                &mut output,
                entry_offset + 8,
                u32_from_usize(term_relative, "term offset")?,
            );
            put_u16(
                &mut output,
                entry_offset + 12,
                u16_from_usize(term.len(), "term length")?,
            );
            put_u16(&mut output, entry_offset + 14, u16::from(*trusted));
            put_u32(&mut output, entry_offset + 16, weight.to_bits());
            first_entry += 1;
        }
    }
    if output.len() > MAX_FILE_BYTES {
        return Err(invalid(format!(
            "compiled lexicon size {} exceeds limit {MAX_FILE_BYTES}",
            output.len()
        )));
    }

    output[..MAGIC_V3.len()].copy_from_slice(MAGIC_V3);
    put_u32(&mut output, 8, FORMAT_VERSION);
    put_u32(
        &mut output,
        12,
        u32_from_usize(HEADER_LEN, "header length")?,
    );
    let file_length =
        u64::try_from(output.len()).map_err(|_| invalid("file length does not fit u64"))?;
    put_u64(&mut output, 16, file_length);
    put_u32(&mut output, 28, u32_from_usize(entry_count, "entry count")?);
    put_u32(&mut output, 32, u32_from_usize(key_count, "key count")?);
    put_u32(
        &mut output,
        36,
        u32_from_usize(syllable_count, "syllable count")?,
    );
    put_u32(
        &mut output,
        40,
        u32_from_usize(max_key_syllables, "maximum key syllables")?,
    );
    put_u64(
        &mut output,
        48,
        u64::try_from(syllable_table_offset)
            .map_err(|_| invalid("syllable table offset does not fit u64"))?,
    );
    put_u64(
        &mut output,
        56,
        u64::try_from(key_table_offset)
            .map_err(|_| invalid("key table offset does not fit u64"))?,
    );
    put_u64(
        &mut output,
        64,
        u64::try_from(entry_table_offset)
            .map_err(|_| invalid("entry table offset does not fit u64"))?,
    );
    put_u64(
        &mut output,
        72,
        u64::try_from(blob_offset).map_err(|_| invalid("blob offset does not fit u64"))?,
    );
    let checksum = crc32(&output[HEADER_LEN..]);
    put_u32(&mut output, 24, checksum);
    validate(&output)?;
    Ok(output)
}

pub(crate) fn write_file(path: &Path, entries: &[SourceEntry]) -> io::Result<()> {
    let bytes = encode(entries)?;
    write_bytes(path, &bytes)
}

pub(crate) fn write_layered_file(path: &Path, entries: &[LayeredSourceEntry]) -> io::Result<()> {
    let bytes = encode_layered(entries)?;
    write_bytes(path, &bytes)
}

fn write_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    let result = (|| {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        if path.exists() {
            fs::remove_file(path)?;
        }
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub(crate) fn key_record(data: &[u8], metadata: &Metadata, index: usize) -> io::Result<KeyRecord> {
    if index >= metadata.key_count {
        return Err(invalid("key index is out of bounds"));
    }
    if metadata.format_version == COMPACT_FORMAT_VERSION {
        let offset = record_offset(
            metadata.key_table_offset,
            index,
            COMPACT_KEY_RECORD_LEN,
            data.len(),
        )?;
        let first_entry = usize_from_u32(read_u32(data, offset + 8)?)?;
        let next_first_entry = if index + 1 == metadata.key_count {
            metadata.entry_count
        } else {
            usize_from_u32(read_u32(data, offset + COMPACT_KEY_RECORD_LEN + 8)?)?
        };
        return Ok(KeyRecord {
            key_offset: usize_from_u32(read_u32(data, offset)?)?,
            key_length: usize::from(read_u16(data, offset + 4)?),
            syllable_count: usize::from(read_u16(data, offset + 6)?),
            first_entry,
            entry_count: next_first_entry
                .checked_sub(first_entry)
                .ok_or_else(|| invalid("key entry ranges are not increasing"))?,
        });
    }
    let offset = record_offset(metadata.key_table_offset, index, KEY_RECORD_LEN, data.len())?;
    Ok(KeyRecord {
        key_offset: usize_from_u32(read_u32(data, offset)?)?,
        key_length: usize::from(read_u16(data, offset + 4)?),
        syllable_count: usize::from(read_u16(data, offset + 6)?),
        first_entry: usize_from_u32(read_u32(data, offset + 8)?)?,
        entry_count: usize_from_u32(read_u32(data, offset + 12)?)?,
    })
}

pub(crate) fn entry_record(
    data: &[u8],
    metadata: &Metadata,
    index: usize,
) -> io::Result<EntryRecord> {
    if index >= metadata.entry_count {
        return Err(invalid("entry index is out of bounds"));
    }
    if metadata.format_version == COMPACT_FORMAT_VERSION {
        let offset = record_offset(
            metadata.entry_table_offset,
            index,
            COMPACT_ENTRY_RECORD_LEN,
            data.len(),
        )?;
        let role_flags = read_u16(data, offset + 6)?;
        if role_flags & !1 != 0 {
            return Err(invalid("entry role flags contain unknown bits"));
        }
        return Ok(EntryRecord {
            term_offset: usize_from_u32(read_u32(data, offset)?)?,
            term_length: usize::from(read_u16(data, offset + 4)?),
            weight: f32::from_bits(read_u32(data, offset + 8)?),
            trusted_for_correction: role_flags & 1 != 0,
        });
    }
    let offset = record_offset(
        metadata.entry_table_offset,
        index,
        ENTRY_RECORD_LEN,
        data.len(),
    )?;
    let role_flags = read_u16(data, offset + 14)?;
    let trusted_for_correction = if metadata.format_version == LEGACY_FORMAT_VERSION {
        if role_flags != 0 {
            return Err(invalid("legacy entry reserved field is non-zero"));
        }
        true
    } else {
        if role_flags & !1 != 0 {
            return Err(invalid("entry role flags contain unknown bits"));
        }
        role_flags & 1 != 0
    };
    if read_u32(data, offset + 20)? != 0 {
        return Err(invalid("entry reserved field is non-zero"));
    }
    Ok(EntryRecord {
        term_offset: usize_from_u32(read_u32(data, offset + 8)?)?,
        term_length: usize::from(read_u16(data, offset + 12)?),
        weight: f32::from_bits(read_u32(data, offset + 16)?),
        trusted_for_correction,
    })
}

/// The stable ID a version-2 or version-3 record stores; version 4 recomputes it from term and key.
fn stored_stable_id(data: &[u8], metadata: &Metadata, index: usize) -> io::Result<Option<u64>> {
    if metadata.format_version == COMPACT_FORMAT_VERSION {
        return Ok(None);
    }
    let offset = record_offset(
        metadata.entry_table_offset,
        index,
        ENTRY_RECORD_LEN,
        data.len(),
    )?;
    read_u64(data, offset).map(Some)
}

/// Rewrites a version-2 or version-3 lexicon in the version-4 layout. The syllable table and the
/// string blob are copied verbatim, so every relative string offset stays valid, and the result is
/// accepted only when every key and entry reads back unchanged.
pub(crate) fn compact(data: &[u8]) -> io::Result<Vec<u8>> {
    let source = validate(data)?.metadata;
    if source.format_version == COMPACT_FORMAT_VERSION {
        return Err(invalid("lexicon is already compact"));
    }
    let key_table_offset = source.key_table_offset;
    let entry_table_offset = checked_table_end(
        key_table_offset,
        source.key_count,
        COMPACT_KEY_RECORD_LEN,
        "key table",
    )?;
    let blob_offset = checked_table_end(
        entry_table_offset,
        source.entry_count,
        COMPACT_ENTRY_RECORD_LEN,
        "entry table",
    )?;
    let mut output = vec![0_u8; blob_offset];
    output[..key_table_offset].copy_from_slice(&data[..key_table_offset]);
    output.extend_from_slice(&data[source.blob_offset..]);
    for index in 0..source.key_count {
        let key = key_record(data, &source, index)?;
        let offset = key_table_offset + index * COMPACT_KEY_RECORD_LEN;
        put_u32(
            &mut output,
            offset,
            u32_from_usize(key.key_offset, "key offset")?,
        );
        put_u16(
            &mut output,
            offset + 4,
            u16_from_usize(key.key_length, "key length")?,
        );
        put_u16(
            &mut output,
            offset + 6,
            u16_from_usize(key.syllable_count, "key syllable count")?,
        );
        put_u32(
            &mut output,
            offset + 8,
            u32_from_usize(key.first_entry, "key first entry")?,
        );
    }
    for index in 0..source.entry_count {
        let entry = entry_record(data, &source, index)?;
        let offset = entry_table_offset + index * COMPACT_ENTRY_RECORD_LEN;
        put_u32(
            &mut output,
            offset,
            u32_from_usize(entry.term_offset, "term offset")?,
        );
        put_u16(
            &mut output,
            offset + 4,
            u16_from_usize(entry.term_length, "term length")?,
        );
        put_u16(
            &mut output,
            offset + 6,
            u16::from(entry.trusted_for_correction),
        );
        put_u32(&mut output, offset + 8, entry.weight.to_bits());
    }
    output[..MAGIC_V4.len()].copy_from_slice(MAGIC_V4);
    put_u32(&mut output, 8, COMPACT_FORMAT_VERSION);
    let file_length =
        u64::try_from(output.len()).map_err(|_| invalid("file length does not fit u64"))?;
    put_u64(&mut output, 16, file_length);
    put_u64(
        &mut output,
        64,
        u64::try_from(entry_table_offset)
            .map_err(|_| invalid("entry table offset does not fit u64"))?,
    );
    put_u64(
        &mut output,
        72,
        u64::try_from(blob_offset).map_err(|_| invalid("blob offset does not fit u64"))?,
    );
    let checksum = crc32(&output[HEADER_LEN..]);
    put_u32(&mut output, 24, checksum);

    let compacted = validate(&output)?.metadata;
    for index in 0..source.key_count {
        let before = key_record(data, &source, index)?;
        let after = key_record(&output, &compacted, index)?;
        if key_text(data, &source, before)? != key_text(&output, &compacted, after)?
            || before.syllable_count != after.syllable_count
            || before.first_entry != after.first_entry
            || before.entry_count != after.entry_count
        {
            return Err(invalid("compact lexicon key does not round-trip"));
        }
    }
    for index in 0..source.entry_count {
        let before = entry_record(data, &source, index)?;
        let after = entry_record(&output, &compacted, index)?;
        if entry_term(data, &source, before)? != entry_term(&output, &compacted, after)?
            || before.weight.to_bits() != after.weight.to_bits()
            || before.trusted_for_correction != after.trusted_for_correction
        {
            return Err(invalid("compact lexicon entry does not round-trip"));
        }
    }
    Ok(output)
}

pub(crate) fn key_text<'a>(
    data: &'a [u8],
    metadata: &Metadata,
    record: KeyRecord,
) -> io::Result<&'a str> {
    blob_string(data, metadata, record.key_offset, record.key_length)
}

pub(crate) fn entry_term<'a>(
    data: &'a [u8],
    metadata: &Metadata,
    record: EntryRecord,
) -> io::Result<&'a str> {
    blob_string(data, metadata, record.term_offset, record.term_length)
}

pub(crate) fn candidate_order(
    left_weight: f32,
    left_term: &str,
    right_weight: f32,
    right_term: &str,
) -> Ordering {
    right_weight
        .partial_cmp(&left_weight)
        .unwrap_or(Ordering::Equal)
        .then_with(|| left_term.chars().count().cmp(&right_term.chars().count()))
        .then_with(|| left_term.cmp(right_term))
}

pub(crate) fn validate_term(term: &str) -> io::Result<()> {
    if term.is_empty()
        || term.len() > MAX_TERM_BYTES
        || term.encode_utf16().count() > MAX_TERM_UTF16
        || term
            .chars()
            .any(|character| character.is_control() || character == '\u{fffd}')
    {
        return Err(invalid(format!("invalid lexicon term: {term:?}")));
    }
    Ok(())
}

fn blob_string<'a>(
    data: &'a [u8],
    metadata: &Metadata,
    relative: usize,
    length: usize,
) -> io::Result<&'a str> {
    let start = metadata
        .blob_offset
        .checked_add(relative)
        .ok_or_else(|| invalid("blob offset overflow"))?;
    let end = start
        .checked_add(length)
        .ok_or_else(|| invalid("blob length overflow"))?;
    if start < metadata.blob_offset || end > data.len() {
        return Err(invalid("blob string exceeds file bounds"));
    }
    std::str::from_utf8(&data[start..end]).map_err(|_| invalid("blob string is not valid UTF-8"))
}

fn append_blob(output: &mut Vec<u8>, blob_offset: usize, value: &[u8]) -> io::Result<usize> {
    let relative = output
        .len()
        .checked_sub(blob_offset)
        .ok_or_else(|| invalid("blob offset exceeds output length"))?;
    let new_length = output
        .len()
        .checked_add(value.len())
        .ok_or_else(|| invalid("compiled lexicon length overflow"))?;
    if new_length > MAX_FILE_BYTES {
        return Err(invalid(format!(
            "compiled lexicon size exceeds limit {MAX_FILE_BYTES}"
        )));
    }
    output.extend_from_slice(value);
    Ok(relative)
}

fn checked_table_end(
    start: usize,
    count: usize,
    record_length: usize,
    name: &str,
) -> io::Result<usize> {
    start
        .checked_add(
            count
                .checked_mul(record_length)
                .ok_or_else(|| invalid(format!("{name} length overflow")))?,
        )
        .ok_or_else(|| invalid(format!("{name} end overflow")))
}

fn record_offset(
    table: usize,
    index: usize,
    record_length: usize,
    file_length: usize,
) -> io::Result<usize> {
    let offset = table
        .checked_add(
            index
                .checked_mul(record_length)
                .ok_or_else(|| invalid("record offset overflow"))?,
        )
        .ok_or_else(|| invalid("record offset overflow"))?;
    let end = offset
        .checked_add(record_length)
        .ok_or_else(|| invalid("record end overflow"))?;
    if end > file_length {
        return Err(invalid("record exceeds file bounds"));
    }
    Ok(offset)
}

fn read_u16(data: &[u8], offset: usize) -> io::Result<u16> {
    let bytes = data
        .get(offset..offset.saturating_add(2))
        .ok_or_else(|| invalid("unexpected end while reading u16"))?;
    Ok(u16::from_le_bytes(
        bytes.try_into().map_err(|_| invalid("invalid u16 width"))?,
    ))
}

fn read_u32(data: &[u8], offset: usize) -> io::Result<u32> {
    let bytes = data
        .get(offset..offset.saturating_add(4))
        .ok_or_else(|| invalid("unexpected end while reading u32"))?;
    Ok(u32::from_le_bytes(
        bytes.try_into().map_err(|_| invalid("invalid u32 width"))?,
    ))
}

fn read_u64(data: &[u8], offset: usize) -> io::Result<u64> {
    let bytes = data
        .get(offset..offset.saturating_add(8))
        .ok_or_else(|| invalid("unexpected end while reading u64"))?;
    Ok(u64::from_le_bytes(
        bytes.try_into().map_err(|_| invalid("invalid u64 width"))?,
    ))
}

fn put_u16(output: &mut [u8], offset: usize, value: u16) {
    output[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(output: &mut [u8], offset: usize, value: u32) {
    output[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(output: &mut [u8], offset: usize, value: u64) {
    output[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn usize_from_u32(value: u32) -> io::Result<usize> {
    usize::try_from(value).map_err(|_| invalid("u32 value does not fit usize"))
}

fn usize_from_u64(value: u64) -> io::Result<usize> {
    usize::try_from(value).map_err(|_| invalid("u64 value does not fit usize"))
}

fn u16_from_usize(value: usize, name: &str) -> io::Result<u16> {
    u16::try_from(value).map_err(|_| invalid(format!("{name} does not fit u16")))
}

fn u32_from_usize(value: usize, name: &str) -> io::Result<u32> {
    u32::try_from(value).map_err(|_| invalid(format!("{name} does not fit u32")))
}

fn pinyin_invalid(error: impl std::fmt::Display) -> io::Error {
    invalid(format!("invalid pinyin: {error}"))
}

pub(crate) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

pub(crate) fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for byte in data {
        crc = (crc >> 8) ^ CRC_TABLE[((crc ^ u32::from(*byte)) & 0xff) as usize];
    }
    !crc
}

const fn crc_table() -> [u32; 256] {
    let mut table = [0_u32; 256];
    let mut index = 0;
    while index < table.len() {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 == 0 {
                value >> 1
            } else {
                (value >> 1) ^ 0xedb8_8320
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}
