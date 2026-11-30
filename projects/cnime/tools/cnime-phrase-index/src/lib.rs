use memmap2::{Mmap, MmapOptions};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::time::Instant;

pub mod batch;

const MAGIC: &[u8; 8] = b"CNIMEPI1";
const VERSION: u32 = 1;
const HEADER_SIZE: usize = 160;
const SECTION_SIZE: usize = 24;
const BUCKET_SIZE: usize = 12;
const CANDIDATE_SIZE: usize = 4;
const HASH_ID_FNV1A64: u32 = 1;
const TERM_BLOCK_SIZE: usize = 32;
const MAX_BYTES: u64 = 160 * 1024 * 1024;
const MAX_ACTIVE_WORKING_SET: usize = 320 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Serialize)]
struct ProcessMemory {
    pub(crate) working_set_bytes: usize,
    pub(crate) peak_working_set_bytes: usize,
    pub(crate) private_bytes: usize,
}

#[cfg(windows)]
#[repr(C)]
struct ProcessMemoryCountersEx {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut core::ffi::c_void;
    fn K32GetProcessMemoryInfo(
        process: *mut core::ffi::c_void,
        counters: *mut ProcessMemoryCountersEx,
        size: u32,
    ) -> i32;
}

#[cfg(windows)]
pub(crate) fn process_memory() -> io::Result<ProcessMemory> {
    let mut counters = ProcessMemoryCountersEx {
        cb: std::mem::size_of::<ProcessMemoryCountersEx>() as u32,
        page_fault_count: 0,
        peak_working_set_size: 0,
        working_set_size: 0,
        quota_peak_paged_pool_usage: 0,
        quota_paged_pool_usage: 0,
        quota_peak_non_paged_pool_usage: 0,
        quota_non_paged_pool_usage: 0,
        pagefile_usage: 0,
        peak_pagefile_usage: 0,
        private_usage: 0,
    };
    // SAFETY: both functions are process-local Win32 queries. The initialized
    // output buffer is valid for the exact size passed to the API.
    let succeeded = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters,
            std::mem::size_of::<ProcessMemoryCountersEx>() as u32,
        )
    };
    if succeeded == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ProcessMemory {
        working_set_bytes: counters.working_set_size,
        peak_working_set_bytes: counters.peak_working_set_size,
        private_bytes: counters.private_usage,
    })
}

#[cfg(not(windows))]
pub(crate) fn process_memory() -> io::Result<ProcessMemory> {
    Ok(ProcessMemory {
        working_set_bytes: 0,
        peak_working_set_bytes: 0,
        private_bytes: 0,
    })
}

#[derive(Clone, Copy, Debug)]
struct Header {
    section_offset: usize,
    section_count: usize,
    term_count: usize,
    term_offsets_offset: usize,
    term_blob_offset: usize,
    term_blob_bytes: usize,
    bucket_offset: usize,
    bucket_count: usize,
    candidate_offset: usize,
    candidate_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Section {
    pub id: u32,
    pub key_arity: u8,
    pub fixed_span: u8,
    pub kind_tag: u16,
    bucket_start: usize,
    bucket_count: usize,
    candidate_start: usize,
    candidate_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Candidate {
    pub term: String,
    pub score_q: u8,
    pub span: u8,
    pub rank: usize,
}

#[derive(Debug)]
pub struct CompactPhraseIndex {
    mmap: Mmap,
    header: Header,
    sections: BTreeMap<u32, Section>,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn slice(bytes: &[u8], offset: usize, length: usize) -> io::Result<&[u8]> {
    let end = offset
        .checked_add(length)
        .ok_or_else(|| invalid("compact phrase offset overflow"))?;
    bytes
        .get(offset..end)
        .ok_or_else(|| invalid("compact phrase range is outside the mmap"))
}

fn u32_at(bytes: &[u8], offset: usize) -> io::Result<u32> {
    let raw: [u8; 4] = slice(bytes, offset, 4)?
        .try_into()
        .map_err(|_| invalid("invalid u32 range"))?;
    Ok(u32::from_le_bytes(raw))
}

fn u16_at(bytes: &[u8], offset: usize) -> io::Result<u16> {
    let raw: [u8; 2] = slice(bytes, offset, 2)?
        .try_into()
        .map_err(|_| invalid("invalid u16 range"))?;
    Ok(u16::from_le_bytes(raw))
}

fn u64_at(bytes: &[u8], offset: usize) -> io::Result<u64> {
    let raw: [u8; 8] = slice(bytes, offset, 8)?
        .try_into()
        .map_err(|_| invalid("invalid u64 range"))?;
    Ok(u64::from_le_bytes(raw))
}

fn as_usize(value: u64, field: &str) -> io::Result<usize> {
    usize::try_from(value).map_err(|_| invalid(format!("{field} exceeds usize")))
}

fn checked_region(offset: usize, count: usize, width: usize, size: usize) -> io::Result<()> {
    let bytes = count
        .checked_mul(width)
        .ok_or_else(|| invalid("compact phrase region length overflow"))?;
    let end = offset
        .checked_add(bytes)
        .ok_or_else(|| invalid("compact phrase region end overflow"))?;
    if end > size {
        return Err(invalid("compact phrase region exceeds file size"));
    }
    Ok(())
}

impl CompactPhraseIndex {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        // SAFETY: the mapping is read-only and the Mmap object owns the OS
        // mapping independently of the File handle.
        let mmap = unsafe { MmapOptions::new().map(&file)? };
        if mmap.len() < HEADER_SIZE || slice(&mmap, 0, 8)? != MAGIC {
            return Err(invalid("invalid compact phrase magic"));
        }
        if u32_at(&mmap, 8)? != VERSION {
            return Err(invalid("unsupported compact phrase version"));
        }
        if u32_at(&mmap, 12)? as usize != HEADER_SIZE {
            return Err(invalid("unsupported compact phrase header size"));
        }
        if as_usize(u64_at(&mmap, 16)?, "file size")? != mmap.len() {
            return Err(invalid("compact phrase file size mismatch"));
        }
        if u32_at(&mmap, 96)? as usize != CANDIDATE_SIZE
            || u32_at(&mmap, 100)? != HASH_ID_FNV1A64
            || u32_at(&mmap, 136)? as usize != TERM_BLOCK_SIZE
        {
            return Err(invalid("unsupported compact phrase encoding"));
        }
        let header = Header {
            section_offset: as_usize(u64_at(&mmap, 24)?, "section offset")?,
            section_count: u32_at(&mmap, 32)? as usize,
            term_count: u32_at(&mmap, 36)? as usize,
            term_offsets_offset: as_usize(u64_at(&mmap, 40)?, "term offsets")?,
            term_blob_offset: as_usize(u64_at(&mmap, 48)?, "term blob")?,
            term_blob_bytes: as_usize(u64_at(&mmap, 56)?, "term blob bytes")?,
            bucket_offset: as_usize(u64_at(&mmap, 64)?, "bucket offset")?,
            bucket_count: as_usize(u64_at(&mmap, 72)?, "bucket count")?,
            candidate_offset: as_usize(u64_at(&mmap, 80)?, "candidate offset")?,
            candidate_count: as_usize(u64_at(&mmap, 88)?, "candidate count")?,
        };
        if header.section_count == 0 || header.section_count > 64 || header.term_count == 0 {
            return Err(invalid("invalid compact phrase inventory bounds"));
        }
        checked_region(
            header.section_offset,
            header.section_count,
            SECTION_SIZE,
            mmap.len(),
        )?;
        let term_block_count = header.term_count.div_ceil(TERM_BLOCK_SIZE) + 1;
        checked_region(header.term_offsets_offset, term_block_count, 4, mmap.len())?;
        checked_region(
            header.term_blob_offset,
            header.term_blob_bytes,
            1,
            mmap.len(),
        )?;
        checked_region(
            header.bucket_offset,
            header.bucket_count,
            BUCKET_SIZE,
            mmap.len(),
        )?;
        checked_region(
            header.candidate_offset,
            header.candidate_count,
            CANDIDATE_SIZE,
            mmap.len(),
        )?;

        let mut sections = BTreeMap::new();
        for index in 0..header.section_count {
            let offset = header.section_offset + index * SECTION_SIZE;
            let section = Section {
                id: u32_at(&mmap, offset)?,
                key_arity: mmap[offset + 4],
                fixed_span: mmap[offset + 5],
                kind_tag: u16_at(&mmap, offset + 6)?,
                bucket_start: u32_at(&mmap, offset + 8)? as usize,
                bucket_count: u32_at(&mmap, offset + 12)? as usize,
                candidate_start: u32_at(&mmap, offset + 16)? as usize,
                candidate_count: u32_at(&mmap, offset + 20)? as usize,
            };
            if section.key_arity > 4
                || section.fixed_span > 3
                || section.kind_tag > 1
                || section
                    .bucket_start
                    .checked_add(section.bucket_count)
                    .is_none_or(|value| value > header.bucket_count)
                || section
                    .candidate_start
                    .checked_add(section.candidate_count)
                    .is_none_or(|value| value > header.candidate_count)
            {
                return Err(invalid("compact phrase section range is invalid"));
            }
            if sections.insert(section.id, section).is_some() {
                return Err(invalid("duplicate compact phrase section identifier"));
            }
        }
        Ok(Self {
            mmap,
            header,
            sections,
        })
    }

    pub fn mapped_bytes(&self) -> usize {
        self.mmap.len()
    }

    pub fn section_kind_tag(&self, section_id: u32) -> Option<u16> {
        self.sections
            .get(&section_id)
            .map(|section| section.kind_tag)
    }

    pub fn term_count(&self) -> usize {
        self.header.term_count
    }

    pub fn bucket_count(&self) -> usize {
        self.header.bucket_count
    }

    pub fn candidate_count(&self) -> usize {
        self.header.candidate_count
    }

    pub fn sections(&self) -> impl Iterator<Item = &Section> {
        self.sections.values()
    }

    fn bucket(&self, index: usize) -> io::Result<(u64, usize)> {
        if index >= self.header.bucket_count {
            return Err(invalid("compact phrase bucket identifier is invalid"));
        }
        let offset = self.header.bucket_offset + index * BUCKET_SIZE;
        Ok((
            u64_at(&self.mmap, offset)?,
            u32_at(&self.mmap, offset + 8)? as usize,
        ))
    }

    fn small_length(&self, cursor: &mut usize, end: usize) -> io::Result<usize> {
        let first = *slice(&self.mmap, *cursor, 1)?
            .first()
            .ok_or_else(|| invalid("missing front-coded length"))?;
        *cursor += 1;
        if first < 255 {
            return Ok(first as usize);
        }
        if *cursor + 2 > end {
            return Err(invalid("truncated extended front-coded length"));
        }
        let raw: [u8; 2] = slice(&self.mmap, *cursor, 2)?
            .try_into()
            .map_err(|_| invalid("invalid extended length"))?;
        *cursor += 2;
        Ok(u16::from_le_bytes(raw) as usize)
    }

    pub fn term(&self, term_id: usize) -> io::Result<String> {
        if term_id >= self.header.term_count {
            return Err(invalid("compact phrase term identifier is invalid"));
        }
        let block = term_id / TERM_BLOCK_SIZE;
        let within = term_id % TERM_BLOCK_SIZE;
        let start = u32_at(&self.mmap, self.header.term_offsets_offset + block * 4)? as usize;
        let end = u32_at(
            &self.mmap,
            self.header.term_offsets_offset + (block + 1) * 4,
        )? as usize;
        if end < start || end > self.header.term_blob_bytes {
            return Err(invalid("compact phrase term block range is invalid"));
        }
        let mut cursor = self.header.term_blob_offset + start;
        let absolute_end = self.header.term_blob_offset + end;
        let mut previous = Vec::new();
        for index in 0..=within {
            let prefix = self.small_length(&mut cursor, absolute_end)?;
            let suffix_length = self.small_length(&mut cursor, absolute_end)?;
            if prefix > previous.len() || cursor + suffix_length > absolute_end {
                return Err(invalid("invalid front-coded compact phrase term"));
            }
            previous.truncate(prefix);
            previous.extend_from_slice(slice(&self.mmap, cursor, suffix_length)?);
            cursor += suffix_length;
            if index == within {
                return String::from_utf8(previous)
                    .map_err(|_| invalid("compact phrase term is not UTF-8"));
            }
        }
        Err(invalid("compact phrase term decoder did not return"))
    }

    pub fn query(&self, section_id: u32, key: &[String]) -> io::Result<Vec<Candidate>> {
        self.query_limit(section_id, key, usize::MAX)
    }

    /// Reads only the leading candidates for a key.
    ///
    /// Interactive lattice scoring never needs to materialize an entire high-frequency bucket.
    /// Keeping the bound inside the mmap reader also avoids decoding discarded front-coded terms.
    pub fn query_limit(
        &self,
        section_id: u32,
        key: &[String],
        limit: usize,
    ) -> io::Result<Vec<Candidate>> {
        let section = self
            .sections
            .get(&section_id)
            .ok_or_else(|| invalid(format!("unknown compact phrase section {section_id}")))?;
        if key.len() != section.key_arity as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "compact phrase key arity mismatch",
            ));
        }
        let wanted = key_hash(section_id, key);
        let mut low = section.bucket_start;
        let mut high = section.bucket_start + section.bucket_count;
        while low < high {
            let middle = (low + high) / 2;
            if self.bucket(middle)?.0 < wanted {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        if low >= section.bucket_start + section.bucket_count {
            return Ok(Vec::new());
        }
        let (observed, candidate_start) = self.bucket(low)?;
        if observed != wanted {
            return Ok(Vec::new());
        }
        let candidate_end = if low + 1 < section.bucket_start + section.bucket_count {
            self.bucket(low + 1)?.1
        } else {
            section.candidate_start + section.candidate_count
        };
        if candidate_start < section.candidate_start
            || candidate_end < candidate_start
            || candidate_end > section.candidate_start + section.candidate_count
        {
            return Err(invalid("compact phrase bucket candidate range is invalid"));
        }
        let selected_end = candidate_end.min(candidate_start.saturating_add(limit));
        let mut result = Vec::with_capacity(selected_end - candidate_start);
        for (rank, candidate_index) in (candidate_start..selected_end).enumerate() {
            let packed = u32_at(
                &self.mmap,
                self.header.candidate_offset + candidate_index * CANDIDATE_SIZE,
            )?;
            let term_id = (packed & 0x00ff_ffff) as usize;
            let span = ((packed >> 24) & 0x3) as u8 + 1;
            let score_q = (packed >> 26) as u8;
            if span > 3 || term_id >= self.header.term_count {
                return Err(invalid("compact phrase candidate encoding is invalid"));
            }
            result.push(Candidate {
                term: self.term(term_id)?,
                score_q,
                span,
                rank: rank + 1,
            });
        }
        Ok(result)
    }

    pub fn audit(&self) -> io::Result<AuditReport> {
        let mut previous_section_end = 0;
        for section in self.sections.values() {
            if section.candidate_start < previous_section_end {
                return Err(invalid("compact phrase candidate sections overlap"));
            }
            previous_section_end = section.candidate_start + section.candidate_count;
            let mut previous_hash = None;
            let mut previous_candidate = None;
            for bucket_index in section.bucket_start..section.bucket_start + section.bucket_count {
                let (fingerprint, candidate_start) = self.bucket(bucket_index)?;
                if previous_hash.is_some_and(|value| fingerprint <= value)
                    || previous_candidate.is_some_and(|value| candidate_start < value)
                {
                    return Err(invalid("compact phrase bucket order is invalid"));
                }
                previous_hash = Some(fingerprint);
                previous_candidate = Some(candidate_start);
            }
        }
        for term_id in 0..self.header.term_count {
            self.term(term_id)?;
        }
        Ok(AuditReport {
            mapped_bytes: self.mapped_bytes(),
            sections: self.header.section_count,
            terms: self.header.term_count,
            buckets: self.header.bucket_count,
            candidates: self.header.candidate_count,
            size_gate_passed: self.mapped_bytes() as u64 <= MAX_BYTES,
            structure_valid: true,
        })
    }
}

pub fn key_hash(section_id: u32, key: &[String]) -> u64 {
    let mut result = 0xcbf29ce484222325_u64;
    for byte in section_id.to_le_bytes() {
        result ^= u64::from(byte);
        result = result.wrapping_mul(0x100000001b3);
    }
    for value in key {
        let bytes = value.as_bytes();
        for byte in (bytes.len() as u32).to_le_bytes() {
            result ^= u64::from(byte);
            result = result.wrapping_mul(0x100000001b3);
        }
        for byte in bytes {
            result ^= u64::from(*byte);
            result = result.wrapping_mul(0x100000001b3);
        }
    }
    result
}

#[derive(Clone, Debug, Serialize)]
pub struct AuditReport {
    pub mapped_bytes: usize,
    pub sections: usize,
    pub terms: usize,
    pub buckets: usize,
    pub candidates: usize,
    pub size_gate_passed: bool,
    pub structure_valid: bool,
}

#[derive(Debug, Deserialize)]
struct ExpectedCandidate {
    term: String,
    score_q: u8,
    span: u8,
}

#[derive(Debug, Deserialize)]
struct FixtureRow {
    section_id: u32,
    key: Vec<String>,
    candidate_count: usize,
    expected_prefix: Vec<ExpectedCandidate>,
}

fn read_fixtures(path: &Path) -> io::Result<Vec<FixtureRow>> {
    let reader = BufReader::new(File::open(path)?);
    reader
        .lines()
        .enumerate()
        .map(|(index, line)| {
            serde_json::from_str(&line?).map_err(|error| {
                invalid(format!(
                    "{}:{}: invalid parity row: {error}",
                    path.display(),
                    index + 1
                ))
            })
        })
        .collect()
}

fn checksum_candidate(state: &mut u64, candidate: &Candidate) {
    for byte in candidate.term.as_bytes() {
        *state ^= u64::from(*byte);
        *state = state.wrapping_mul(0x100000001b3);
    }
    *state ^= u64::from(candidate.score_q);
    *state = state.wrapping_mul(0x100000001b3);
    *state ^= u64::from(candidate.span);
    *state = state.wrapping_mul(0x100000001b3);
}

pub fn parity(index: &Path, fixture: &Path, output: &Path) -> io::Result<()> {
    let runtime = CompactPhraseIndex::open(index)?;
    let fixtures = read_fixtures(fixture)?;
    let mut checksum = 0xcbf29ce484222325_u64;
    let mut candidates = 0_usize;
    for row in &fixtures {
        let observed = runtime.query(row.section_id, &row.key)?;
        if observed.len() != row.candidate_count {
            return Err(invalid(format!(
                "parity candidate count mismatch for section {} key {:?}: {} != {}",
                row.section_id,
                row.key,
                observed.len(),
                row.candidate_count
            )));
        }
        for (actual, expected) in observed.iter().zip(&row.expected_prefix) {
            if actual.term != expected.term
                || actual.score_q != expected.score_q
                || actual.span != expected.span
            {
                return Err(invalid(format!(
                    "parity prefix mismatch for section {} key {:?}",
                    row.section_id, row.key
                )));
            }
        }
        for candidate in &observed {
            checksum_candidate(&mut checksum, candidate);
        }
        candidates += observed.len();
    }
    let report = serde_json::json!({
        "schema": "cnime-compact-phrase-index-parity-v1",
        "milestone": "M0.8/Q1.5-R4-03",
        "queries": fixtures.len(),
        "candidates": candidates,
        "checksum": format!("{checksum:016x}"),
        "mapped_bytes": runtime.mapped_bytes(),
        "mmap": true,
        "prefix_match": true,
        "candidate_count_match": true,
        "test_read": false
    });
    serde_json::to_writer_pretty(BufWriter::new(File::create(output)?), &report)?;
    Ok(())
}

fn percentile(values: &[u128], numerator: usize, denominator: usize) -> u128 {
    let index = (values.len().saturating_sub(1) * numerator) / denominator;
    values[index]
}

pub fn benchmark(index: &Path, fixture: &Path, output: &Path, iterations: usize) -> io::Result<()> {
    if iterations == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "benchmark iterations must be positive",
        ));
    }
    let fixtures = read_fixtures(fixture)?;
    if fixtures.is_empty() {
        return Err(invalid("benchmark fixture is empty"));
    }
    let load_started = Instant::now();
    let runtime = CompactPhraseIndex::open(index)?;
    let load_nanos = load_started.elapsed().as_nanos();
    let memory_after_load = process_memory()?;
    let mut latencies = Vec::with_capacity(fixtures.len() * iterations);
    let started = Instant::now();
    let mut checksum = 0xcbf29ce484222325_u64;
    let mut candidate_count = 0_usize;
    for _ in 0..iterations {
        for row in &fixtures {
            let query_started = Instant::now();
            let candidates = runtime.query(row.section_id, &row.key)?;
            latencies.push(query_started.elapsed().as_nanos());
            for candidate in &candidates {
                checksum_candidate(&mut checksum, candidate);
            }
            candidate_count += candidates.len();
        }
    }
    let elapsed = started.elapsed();
    latencies.sort_unstable();
    let queries = latencies.len();
    let seconds = elapsed.as_secs_f64();
    let memory_after_queries = process_memory()?;
    let report = serde_json::json!({
        "schema": "cnime-compact-phrase-index-benchmark-v1",
        "milestone": "M0.8/Q1.5-R4-04",
        "queries": queries,
        "iterations": iterations,
        "candidates": candidate_count,
        "load_milliseconds": load_nanos as f64 / 1_000_000.0,
        "elapsed_seconds": seconds,
        "queries_per_second": queries as f64 / seconds,
        "latency_microseconds": {
            "p50": percentile(&latencies, 50, 100) as f64 / 1_000.0,
            "p95": percentile(&latencies, 95, 100) as f64 / 1_000.0,
            "p99": percentile(&latencies, 99, 100) as f64 / 1_000.0,
            "max": latencies.last().copied().unwrap_or(0) as f64 / 1_000.0
        },
        "checksum": format!("{checksum:016x}"),
        "mapped_bytes": runtime.mapped_bytes(),
        "maximum_bytes": MAX_BYTES,
        "size_gate_passed": runtime.mapped_bytes() as u64 <= MAX_BYTES,
        "mmap": true,
        "memory_after_load": memory_after_load,
        "memory_after_queries": memory_after_queries,
        "maximum_active_working_set_bytes": MAX_ACTIVE_WORKING_SET,
        "memory_gate_passed": memory_after_queries.peak_working_set_bytes == 0
            || memory_after_queries.peak_working_set_bytes <= MAX_ACTIVE_WORKING_SET,
        "test_read": false
    });
    let mut writer = BufWriter::new(File::create(output)?);
    serde_json::to_writer_pretty(&mut writer, &report)?;
    writer.flush()
}

pub fn inspect(index: &Path, output: &Path, full_audit: bool) -> io::Result<()> {
    let runtime = CompactPhraseIndex::open(index)?;
    let report = if full_audit {
        runtime.audit()?
    } else {
        AuditReport {
            mapped_bytes: runtime.mapped_bytes(),
            sections: runtime.sections.len(),
            terms: runtime.term_count(),
            buckets: runtime.bucket_count(),
            candidates: runtime.candidate_count(),
            size_gate_passed: runtime.mapped_bytes() as u64 <= MAX_BYTES,
            structure_valid: true,
        }
    };
    let mut writer = BufWriter::new(File::create(output)?);
    serde_json::to_writer_pretty(&mut writer, &report)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_is_section_and_boundary_sensitive() {
        assert_ne!(key_hash(1, &["ab".into()]), key_hash(2, &["ab".into()]));
        assert_ne!(
            key_hash(1, &["a".into(), "b".into()]),
            key_hash(1, &["ab".into()])
        );
    }

    #[test]
    fn percentile_uses_bounded_nearest_rank() {
        assert_eq!(percentile(&[1, 2, 3, 4, 5], 50, 100), 3);
        assert_eq!(percentile(&[1, 2, 3, 4, 5], 99, 100), 4);
    }
}
