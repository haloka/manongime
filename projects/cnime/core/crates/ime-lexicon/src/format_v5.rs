use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use ime_pinyin::normalize_reading;

use crate::{LayeredSourceEntry, LexiconLayerRole, SourceEntry, stable_candidate_id};

pub const FORMAT_VERSION: u32 = 5;
pub const COMPACT_V5_FORMAT_VERSION: u32 = FORMAT_VERSION;
pub const MAX_FILE_BYTES: usize = 1024 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 12_000_000;
pub const MAX_KEYS: usize = 8_000_000;
pub const MAX_SYLLABLE_TABLE: usize = 2_048;
pub const MAX_KEY_BYTES: usize = 256;
pub const MAX_TERM_BYTES: usize = 1_024;
pub const MAX_TERM_UTF16: usize = 128;

const MAGIC_V5: &[u8; 8] = b"CNIMELX5";
const HEADER_LEN_V5: usize = 64;
const BLOCK_KEYS: usize = 64;
const MAX_HUFFMAN_BITS: usize = 15;
const MAX_HUFFMAN_CHARS_PER_SYLLABLE: usize = 510;
const CRC_TABLE: [u32; 256] = crc_table();

#[derive(Clone, Copy, Debug)]
pub(crate) struct Metadata {
    pub format_version: u32,
    pub file_bytes: usize,
    pub entry_count: usize,
    pub key_count: usize,
    pub syllable_count: usize,
    pub max_key_syllables: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct DecodedEntry {
    pub term: String,
    pub weight: f32,
    pub trusted_for_correction: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct V5Metadata {
    pub file_bytes: usize,
    pub entry_count: usize,
    pub key_count: usize,
    pub syllable_count: usize,
    pub max_key_syllables: usize,
    pub block_count: usize,
    pub blocks_offset: usize,
    pub block_dir_offset: usize,
}

#[derive(Clone, Debug)]
struct CanonicalHuffman {
    chars: Vec<char>,
    // Decoder tables (lengths 1..=MAX_HUFFMAN_BITS)
    counts: [u16; MAX_HUFFMAN_BITS + 1],
    first_code: [u32; MAX_HUFFMAN_BITS + 1],
    first_sym: [u16; MAX_HUFFMAN_BITS + 1],
    symbols: Vec<u16>,
}

struct HuffmanEncoder {
    chars: Vec<char>,
    char_to_sym: HashMap<char, u16>,
    enc_code: Vec<u16>,
    enc_len: Vec<u8>,
}

impl CanonicalHuffman {
    fn from_chars_and_lengths(chars: Vec<char>, lengths: Vec<u8>) -> io::Result<Self> {
        let sym_count = chars.len() + 1;
        if lengths.len() != sym_count {
            return Err(invalid("v5 huffman length table mismatch"));
        }
        let mut counts = [0_u16; MAX_HUFFMAN_BITS + 1];
        for &l in &lengths {
            let l_us = usize::from(l);
            if l == 0 || l_us > MAX_HUFFMAN_BITS {
                return Err(invalid("v5 huffman invalid code length"));
            }
            counts[l_us] += 1;
        }
        // Verify Kraft inequality equals 1 (or strictly <= 1 for valid prefix tree).
        let mut kraft: u32 = 0;
        for (bits, &count) in counts.iter().enumerate().take(MAX_HUFFMAN_BITS + 1).skip(1) {
            kraft += u32::from(count) << (MAX_HUFFMAN_BITS - bits);
        }
        if kraft > (1_u32 << MAX_HUFFMAN_BITS) {
            return Err(invalid("v5 huffman violates Kraft inequality"));
        }

        let mut first_code = [0_u32; MAX_HUFFMAN_BITS + 1];
        let mut first_sym = [0_u16; MAX_HUFFMAN_BITS + 1];
        let mut code: u32 = 0;
        let mut sym_cursor: u16 = 0;
        for bits in 1..=MAX_HUFFMAN_BITS {
            code = (code + u32::from(counts[bits - 1])) << 1;
            first_code[bits] = code;
            first_sym[bits] = sym_cursor;
            sym_cursor = sym_cursor.saturating_add(counts[bits]);
        }

        let mut symbols = vec![0_u16; usize::from(sym_cursor)];
        let mut offsets = first_sym;
        for (sym, &len) in lengths.iter().enumerate() {
            let l_us = usize::from(len);
            let dst = usize::from(offsets[l_us]);
            offsets[l_us] += 1;
            symbols[dst] = sym as u16;
        }

        Ok(Self {
            chars,
            counts,
            first_code,
            first_sym,
            symbols,
        })
    }

    fn decode_char(&self, br: &mut BitReader<'_>) -> io::Result<char> {
        let mut code: u32 = 0;
        for bits in 1..=MAX_HUFFMAN_BITS {
            let b = br.read_bit()?;
            code = (code << 1) | u32::from(b);
            let cnt = u32::from(self.counts[bits]);
            if cnt > 0 && code >= self.first_code[bits] && code - self.first_code[bits] < cnt {
                let idx = usize::from(self.first_sym[bits]) + (code - self.first_code[bits]) as usize;
                let sym = usize::from(self.symbols[idx]);
                if sym < self.chars.len() {
                    return Ok(self.chars[sym]);
                }
                let raw = br.read_bits(32)?;
                return char::from_u32(raw).ok_or_else(|| invalid("v5 invalid escaped char"));
            }
        }
        Err(invalid("v5 corrupt huffman bitstream"))
    }
}

impl HuffmanEncoder {
    fn build_from_freqs(char_freqs: &[(char, u64)], escape_freq: u64) -> io::Result<Self> {
        let mut sorted = char_freqs.to_vec();
        sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let kept = sorted.len().min(MAX_HUFFMAN_CHARS_PER_SYLLABLE);
        let overflow_escape: u64 = sorted[kept..].iter().map(|(_, f)| *f).sum();
        let chars: Vec<char> = sorted[..kept].iter().map(|(c, _)| *c).collect();
        let mut freqs: Vec<u64> = sorted[..kept].iter().map(|(_, f)| (*f).max(1)).collect();
        freqs.push((escape_freq + overflow_escape).max(1));
        let lengths = package_merge_lengths(&freqs, MAX_HUFFMAN_BITS);

        let sym_count = chars.len() + 1;
        let mut counts = [0_u16; MAX_HUFFMAN_BITS + 1];
        for &l in &lengths {
            counts[usize::from(l)] += 1;
        }
        let mut next_code = [0_u32; MAX_HUFFMAN_BITS + 1];
        let mut code: u32 = 0;
        for bits in 1..=MAX_HUFFMAN_BITS {
            code = (code + u32::from(counts[bits - 1])) << 1;
            next_code[bits] = code;
        }
        let mut enc_code = vec![0_u16; sym_count];
        let mut enc_len = vec![0_u8; sym_count];
        for (sym, &len) in lengths.iter().enumerate() {
            let l_us = usize::from(len);
            enc_code[sym] = next_code[l_us] as u16;
            enc_len[sym] = len;
            next_code[l_us] += 1;
        }
        let mut char_to_sym = HashMap::with_capacity(chars.len());
        for (i, &ch) in chars.iter().enumerate() {
            char_to_sym.insert(ch, i as u16);
        }
        Ok(Self {
            chars,
            char_to_sym,
            enc_code,
            enc_len,
        })
    }

    fn encode_char(&self, ch: char, bw: &mut BitWriter) {
        let esc = self.chars.len();
        if let Some(&sym) = self.char_to_sym.get(&ch) {
            let idx = usize::from(sym);
            bw.write_bits(u32::from(self.enc_code[idx]), self.enc_len[idx]);
        } else {
            bw.write_bits(u32::from(self.enc_code[esc]), self.enc_len[esc]);
            bw.write_bits(ch as u32, 32);
        }
    }
}

/// Package-Merge length-limited optimal prefix code calculation (guaranteed max_len <= max_bits).
fn package_merge_lengths(freqs: &[u64], max_bits: usize) -> Vec<u8> {
    let n = freqs.len();
    if n <= 1 {
        return vec![1; n];
    }
    #[derive(Clone)]
    enum PkgNode {
        Leaf(usize),
        Merge(usize, usize),
    }
    let mut arena: Vec<PkgNode> = Vec::with_capacity(n * 4);
    let mut leaves: Vec<(u64, usize)> = freqs
        .iter()
        .enumerate()
        .map(|(i, &f)| {
            let id = arena.len();
            arena.push(PkgNode::Leaf(i));
            (f.max(1), id)
        })
        .collect();
    leaves.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut active = leaves.clone();
    for _ in 1..max_bits {
        let mut next = Vec::with_capacity(leaves.len() + active.len() / 2);
        let mut i = 0;
        while i + 1 < active.len() {
            let (w0, id0) = active[i];
            let (w1, id1) = active[i + 1];
            let id = arena.len();
            arena.push(PkgNode::Merge(id0, id1));
            next.push((w0.saturating_add(w1), id));
            i += 2;
        }
        next.extend_from_slice(&leaves);
        next.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        active = next;
    }

    let mut lengths = vec![0_u8; n];
    let mut stack = Vec::new();
    for &(_, root) in active.iter().take(2 * n - 2) {
        stack.push(root);
        while let Some(node_id) = stack.pop() {
            match arena[node_id] {
                PkgNode::Leaf(sym) => lengths[sym] = lengths[sym].saturating_add(1),
                PkgNode::Merge(a, b) => {
                    stack.push(a);
                    stack.push(b);
                }
            }
        }
    }
    lengths
}

struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    bits_in_cur: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            cur: 0,
            bits_in_cur: 0,
        }
    }

    fn write_bits(&mut self, value: u32, num_bits: u8) {
        for shift in (0..num_bits).rev() {
            let bit = ((value >> shift) & 1) as u8;
            self.cur = (self.cur << 1) | bit;
            self.bits_in_cur += 1;
            if self.bits_in_cur == 8 {
                self.bytes.push(self.cur);
                self.cur = 0;
                self.bits_in_cur = 0;
            }
        }
    }

    fn finish_aligned(mut self) -> Vec<u8> {
        if self.bits_in_cur > 0 {
            self.cur <<= 8 - self.bits_in_cur;
            self.bytes.push(self.cur);
        }
        self.bytes
    }
}

struct BitReader<'a> {
    bytes: &'a [u8],
    byte_pos: usize,
    bit_pos: u8,
}

impl<'a> BitReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            byte_pos: 0,
            bit_pos: 0,
        }
    }

    fn read_bit(&mut self) -> io::Result<u8> {
        let byte = *self
            .bytes
            .get(self.byte_pos)
            .ok_or_else(|| invalid("v5 unexpected end of bitstream"))?;
        let bit = (byte >> (7 - self.bit_pos)) & 1;
        self.bit_pos += 1;
        if self.bit_pos == 8 {
            self.bit_pos = 0;
            self.byte_pos += 1;
        }
        Ok(bit)
    }

    fn read_bits(&mut self, count: u8) -> io::Result<u32> {
        let mut acc = 0_u32;
        for _ in 0..count {
            acc = (acc << 1) | u32::from(self.read_bit()?);
        }
        Ok(acc)
    }

    fn consumed_bytes(self) -> usize {
        if self.bit_pos == 0 {
            self.byte_pos
        } else {
            self.byte_pos + 1
        }
    }
}

fn write_varint_u32(out: &mut Vec<u8>, mut v: u32) {
    while v >= 0x80 {
        out.push(((v as u8) & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn read_varint_u32(data: &[u8], pos: &mut usize) -> io::Result<u32> {
    let mut val = 0_u32;
    let mut shift = 0_u32;
    for _ in 0..5 {
        let b = *data
            .get(*pos)
            .ok_or_else(|| invalid("v5 unexpected eof in varint"))?;
        *pos += 1;
        val |= u32::from(b & 0x7f) << shift;
        if b < 0x80 {
            return Ok(val);
        }
        shift += 7;
    }
    Err(invalid("v5 varint overflow"))
}

fn quantize_weight(weight: f32) -> u32 {
    weight.to_bits() >> 8
}

fn dequantize_weight(q: u32) -> f32 {
    f32::from_bits(q << 8)
}

#[derive(Clone, Copy, Debug)]
struct AnchorSpan {
    start: u32,
    len: u16,
}

#[derive(Clone, Debug)]
enum OneSyllableSlot {
    Unloaded,
    Absent,
    Loaded(Arc<[DecodedEntry]>),
}

#[derive(Clone, Copy, Debug)]
struct TopCharReadings {
    count: u8,
    readings: [(u16, f32); 2],
}

impl TopCharReadings {
    fn insert(&mut self, sid: u16, weight: f32) {
        if self.readings[0].0 == sid {
            self.readings[0].1 = self.readings[0].1.max(weight);
            return;
        }
        if self.count == 1 {
            if weight > self.readings[0].1 {
                self.readings[1] = self.readings[0];
                self.readings[0] = (sid, weight);
            } else {
                self.readings[1] = (sid, weight);
            }
            self.count = 2;
            return;
        }
        if self.readings[1].0 == sid {
            self.readings[1].1 = self.readings[1].1.max(weight);
            if self.readings[1].1 > self.readings[0].1 {
                self.readings.swap(0, 1);
            }
            return;
        }
        if weight > self.readings[0].1 {
            self.readings[1] = self.readings[0];
            self.readings[0] = (sid, weight);
        } else if weight > self.readings[1].1 {
            self.readings[1] = (sid, weight);
        }
    }
}

pub(crate) struct V5Index {
    pub metadata: V5Metadata,
    pub syllables: Vec<String>,
    syllable_to_id: HashMap<String, u16>,
    huffmans: Vec<CanonicalHuffman>,
    // Sparse anchor keys for blocks 0..block_count (each anchor stored in flat arena)
    anchor_syls: Vec<u16>,
    anchor_spans: Vec<AnchorSpan>,
    block_offsets: Vec<u32>,
    // Lazily decoded, evictable 1-syllable caches for O(1) warm / O(log B) cold lattice lookups
    one_syllable: RwLock<Vec<OneSyllableSlot>>,
    // Lazily built O(1) reverse map from single trusted Han char to its top-2 readings
    char_readings: OnceLock<HashMap<char, TopCharReadings>>,
}

impl V5Index {
    #[allow(dead_code)]
    pub fn parse_and_validate(data: &[u8]) -> io::Result<Self> {
        Self::parse_and_validate_with_options(data, true)
    }

    pub fn parse_and_validate_with_options(data: &[u8], verify_crc: bool) -> io::Result<Self> {
        if data.len() < HEADER_LEN_V5 || data.len() > MAX_FILE_BYTES {
            return Err(invalid("v5 lexicon header truncated or oversized"));
        }
        if &data[..8] != MAGIC_V5 {
            return Err(invalid("v5 magic mismatch"));
        }
        let version = read_u32(data, 8)?;
        let header_len = read_u32(data, 12)? as usize;
        let file_length_u64 = read_u64(data, 16)?;
        let stored_crc = read_u32(data, 24)?;
        if version != COMPACT_V5_FORMAT_VERSION
            || header_len != HEADER_LEN_V5
            || file_length_u64 != data.len() as u64
        {
            return Err(invalid("v5 header metadata mismatch"));
        }
        let file_length = data.len();
        if verify_crc && crc32(&data[HEADER_LEN_V5..]) != stored_crc {
            return Err(invalid("v5 lexicon CRC32 verification failed"));
        }

        let entry_count = read_u32(data, 28)? as usize;
        let key_count = read_u32(data, 32)? as usize;
        let syllable_count = read_u32(data, 36)? as usize;
        let max_key_syllables = read_u32(data, 40)? as usize;
        let block_count = read_u32(data, 44)? as usize;
        let syllables_offset = read_u32(data, 48)? as usize;
        let huffman_offset = read_u32(data, 52)? as usize;
        let blocks_offset = read_u32(data, 56)? as usize;
        let block_dir_offset = read_u32(data, 60)? as usize;

        let dir_end = block_count
            .checked_mul(4)
            .and_then(|bytes| block_dir_offset.checked_add(bytes));
        if entry_count == 0
            || key_count == 0
            || syllable_count == 0
            || entry_count > MAX_ENTRIES
            || key_count > MAX_KEYS
            || syllable_count > MAX_SYLLABLE_TABLE
            || block_count != key_count.div_ceil(BLOCK_KEYS)
            || syllables_offset != HEADER_LEN_V5
            || !(syllables_offset < huffman_offset
                && huffman_offset < blocks_offset
                && blocks_offset < block_dir_offset
                && dir_end == Some(file_length))
        {
            return Err(invalid("v5 section layout out of bounds"));
        }

        // Parse syllable table
        let mut pos = syllables_offset;
        let mut syllables = Vec::with_capacity(syllable_count);
        let mut syllable_to_id = HashMap::with_capacity(syllable_count);
        for id in 0..syllable_count {
            let slen = *data
                .get(pos)
                .ok_or_else(|| invalid("v5 syllable table eof"))? as usize;
            pos += 1;
            let raw = data
                .get(pos..pos + slen)
                .ok_or_else(|| invalid("v5 syllable string eof"))?;
            pos += slen;
            let s = std::str::from_utf8(raw).map_err(|_| invalid("v5 non-utf8 syllable"))?;
            syllable_to_id.insert(s.to_owned(), id as u16);
            syllables.push(s.to_owned());
        }
        if pos != huffman_offset {
            return Err(invalid("v5 syllable table end mismatch"));
        }

        // Parse per-syllable Huffman tables
        let mut huffmans = Vec::with_capacity(syllable_count);
        for _ in 0..syllable_count {
            let c_cnt = read_u16(data, pos)? as usize;
            pos += 2;
            if c_cnt > MAX_HUFFMAN_CHARS_PER_SYLLABLE {
                return Err(invalid("v5 huffman char count exceeds limit"));
            }
            let mut chars = Vec::with_capacity(c_cnt);
            for _ in 0..c_cnt {
                let cp = read_varint_u32(data, &mut pos)?;
                chars.push(char::from_u32(cp).ok_or_else(|| invalid("v5 invalid char cp"))?);
            }
            let lengths_raw = data
                .get(pos..pos + c_cnt + 1)
                .ok_or_else(|| invalid("v5 huffman lengths eof"))?;
            pos += c_cnt + 1;
            huffmans.push(CanonicalHuffman::from_chars_and_lengths(
                chars,
                lengths_raw.to_vec(),
            )?);
        }
        if pos != blocks_offset {
            return Err(invalid("v5 huffman table end mismatch"));
        }

        // Parse block directory and first key of each block (sparse anchor directory)
        let mut block_offsets = Vec::with_capacity(block_count);
        let mut anchor_syls = Vec::with_capacity(block_count * 4);
        let mut anchor_spans: Vec<AnchorSpan> = Vec::with_capacity(block_count);
        let mut prev_offset = 0_usize;
        for b in 0..block_count {
            let rel = read_u32(data, block_dir_offset + b * 4)? as usize;
            let abs = blocks_offset
                .checked_add(rel)
                .ok_or_else(|| invalid("v5 block offset overflow"))?;
            if (b > 0 && rel <= prev_offset) || abs >= block_dir_offset {
                return Err(invalid("v5 block offset invalid"));
            }
            prev_offset = rel;
            block_offsets.push(rel as u32);
            let mut kpos = abs;
            let klen = *data.get(kpos).ok_or_else(|| invalid("v5 block anchor eof"))? as usize;
            kpos = kpos.checked_add(1).ok_or_else(|| invalid("v5 anchor kpos overflow"))?;
            let start = u32::try_from(anchor_syls.len())
                .map_err(|_| invalid("v5 anchor arena overflow"))?;
            let span_len = u16::try_from(klen).map_err(|_| invalid("v5 anchor length overflow"))?;
            for _ in 0..klen {
                let sid = read_varint_u32(data, &mut kpos)? as usize;
                if sid >= syllable_count {
                    return Err(invalid("v5 anchor syllable id out of range"));
                }
                anchor_syls.push(sid as u16);
            }
            if let Some(prev_span) = anchor_spans.last() {
                let prev_slice = &anchor_syls[prev_span.start as usize..prev_span.start as usize + usize::from(prev_span.len)];
                let cur_slice = &anchor_syls[start as usize..start as usize + klen];
                if cur_slice <= prev_slice {
                    return Err(invalid("v5 anchor keys not strictly ordered"));
                }
            }
            anchor_spans.push(AnchorSpan {
                start,
                len: span_len,
            });
        }

        Ok(Self {
            metadata: V5Metadata {
                file_bytes: file_length,
                entry_count,
                key_count,
                syllable_count,
                max_key_syllables,
                block_count,
                blocks_offset,
                block_dir_offset,
            },
            syllables,
            syllable_to_id,
            huffmans,
            anchor_syls,
            anchor_spans,
            block_offsets,
            one_syllable: RwLock::new(vec![OneSyllableSlot::Unloaded; syllable_count]),
            char_readings: OnceLock::new(),
        })
    }

    pub const fn lookup_bytes(&self) -> usize {
        self.anchor_syls.len() * std::mem::size_of::<u16>()
            + self.anchor_spans.len() * std::mem::size_of::<AnchorSpan>()
            + self.block_offsets.len() * std::mem::size_of::<u32>()
    }

    #[must_use]
    pub fn syllable_id(&self, syl: &str) -> Option<u16> {
        self.syllable_to_id.get(syl).copied()
    }

    /// Reads only the first entry's quantized frequency weight and trust flag for `wanted_ids`
    /// without decoding Huffman terms or populating caches. Used by T9 path selection.
    pub fn peek_top_weight(
        &self,
        data: &[u8],
        wanted_ids: &[u16],
    ) -> io::Result<Option<(f32, bool)>> {
        if wanted_ids.is_empty() {
            return Ok(None);
        }
        if wanted_ids.len() == 1 {
            let guard = self
                .one_syllable
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            match guard.get(usize::from(wanted_ids[0])) {
                Some(OneSyllableSlot::Loaded(arc)) => {
                    return Ok(arc
                        .first()
                        .map(|entry| (entry.weight, entry.trusted_for_correction)));
                }
                Some(OneSyllableSlot::Absent) => return Ok(None),
                Some(OneSyllableSlot::Unloaded) | None => {}
            }
        }
        let Some((pos, payload_end, entry_count)) = self.find_key_payload(data, wanted_ids)? else {
            return Ok(None);
        };
        if entry_count == 0 || payload_end.saturating_sub(pos) < 4 {
            return Ok(None);
        }
        let meta = data[pos];
        let b0 = u32::from(data[pos + 1]);
        let b1 = u32::from(data[pos + 2]);
        let b2 = u32::from(data[pos + 3]);
        Ok(Some((dequantize_weight(b0 | (b1 << 8) | (b2 << 16)), (meta & 1) != 0)))
    }

    pub fn clear_one_syllable_cache(&self) {
        let mut guard = self
            .one_syllable
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        for slot in guard.iter_mut() {
            *slot = OneSyllableSlot::Unloaded;
        }
    }

    pub fn lookup_one_syllable(
        &self,
        data: &[u8],
        wanted: &str,
    ) -> io::Result<Option<Arc<[DecodedEntry]>>> {
        if wanted.contains(' ') {
            return Ok(None);
        }
        let Some(&sid) = self.syllable_to_id.get(wanted) else {
            return Ok(None);
        };
        self.lookup_one_syllable_by_id(data, sid)
    }

    fn char_readings_map(&self, data: &[u8]) -> io::Result<&HashMap<char, TopCharReadings>> {
        if let Some(map) = self.char_readings.get() {
            return Ok(map);
        }
        let mut built = HashMap::<char, TopCharReadings>::with_capacity(8_192);
        for sid in 0..self.metadata.syllable_count {
            let sid_u16 = sid as u16;
            let Some(entries) = self.lookup_one_syllable_by_id(data, sid_u16)? else {
                continue;
            };
            for entry in entries.iter() {
                if !entry.trusted_for_correction {
                    continue;
                }
                let mut chars = entry.term.chars();
                let (Some(ch), None) = (chars.next(), chars.next()) else {
                    continue;
                };
                built
                    .entry(ch)
                    .and_modify(|top| top.insert(sid_u16, entry.weight))
                    .or_insert_with(|| TopCharReadings {
                        count: 1,
                        readings: [(sid_u16, entry.weight), (0, 0.0)],
                    });
            }
        }
        Ok(self.char_readings.get_or_init(|| built))
    }

    /// Returns up to 2 highest-weight trusted single-syllable readings for `ch` in O(1) time
    /// after a one-time scan over the 1-syllable buckets (`0..syllable_count`).
    pub fn top_trusted_readings_for_char<'a>(
        &'a self,
        data: &[u8],
        ch: char,
    ) -> io::Result<([(&'a str, f32); 2], usize)> {
        let map = self.char_readings_map(data)?;
        let Some(top) = map.get(&ch) else {
            return Ok(([("", 0.0); 2], 0));
        };
        let mut out = [("", 0.0_f32); 2];
        let count = usize::from(top.count).min(2);
        for idx in 0..count {
            let (sid, weight) = top.readings[idx];
            if let Some(syl) = self.syllables.get(usize::from(sid)) {
                out[idx] = (syl.as_str(), weight);
            }
        }
        Ok((out, count))
    }

    fn lookup_one_syllable_by_id(
        &self,
        data: &[u8],
        sid: u16,
    ) -> io::Result<Option<Arc<[DecodedEntry]>>> {
        let idx = usize::from(sid);
        {
            let guard = self
                .one_syllable
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            match guard.get(idx) {
                Some(OneSyllableSlot::Loaded(arc)) => return Ok(Some(Arc::clone(arc))),
                Some(OneSyllableSlot::Absent) => return Ok(None),
                Some(OneSyllableSlot::Unloaded) | None => {}
            }
        }
        let decoded: Option<Arc<[DecodedEntry]>> = self
            .lookup_ids(data, &[sid], usize::MAX)?
            .map(Arc::from);
        let mut guard = self
            .one_syllable
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = guard.get_mut(idx) {
            *slot = match &decoded {
                Some(arc) => OneSyllableSlot::Loaded(Arc::clone(arc)),
                None => OneSyllableSlot::Absent,
            };
        }
        Ok(decoded)
    }

    pub fn lookup_key(
        &self,
        data: &[u8],
        wanted: &str,
        limit: usize,
    ) -> io::Result<Option<Vec<DecodedEntry>>> {
        if limit == 0 || wanted.is_empty() {
            return Ok(None);
        }
        let mut wanted_ids = Vec::with_capacity(8);
        for tok in wanted.split_ascii_whitespace() {
            let Some(&sid) = self.syllable_to_id.get(tok) else {
                return Ok(None);
            };
            wanted_ids.push(sid);
        }
        if wanted_ids.is_empty() {
            return Ok(None);
        }
        if wanted_ids.len() == 1 {
            return Ok(self
                .lookup_one_syllable_by_id(data, wanted_ids[0])?
                .map(|arc| arc.iter().take(limit).cloned().collect()));
        }
        self.lookup_ids(data, &wanted_ids, limit)
    }

    fn lookup_ids(
        &self,
        data: &[u8],
        wanted_ids: &[u16],
        limit: usize,
    ) -> io::Result<Option<Vec<DecodedEntry>>> {
        let Some((pos, payload_end, entry_count)) = self.find_key_payload(data, wanted_ids)? else {
            return Ok(None);
        };
        self.decode_entries(&data[pos..payload_end], wanted_ids, entry_count, limit)
            .map(Some)
    }

    fn find_key_payload(
        &self,
        data: &[u8],
        wanted_ids: &[u16],
    ) -> io::Result<Option<(usize, usize, usize)>> {
        let block_idx = self.anchor_spans.partition_point(|span| {
            let start = span.start as usize;
            let end = start + usize::from(span.len);
            self.anchor_syls[start..end].cmp(wanted_ids) != Ordering::Greater
        });
        if block_idx == 0 {
            return Ok(None);
        }
        let b = block_idx - 1;
        let block_start = self.metadata.blocks_offset + self.block_offsets[b] as usize;
        let block_end = if b + 1 < self.metadata.block_count {
            self.metadata.blocks_offset + self.block_offsets[b + 1] as usize
        } else {
            self.metadata.block_dir_offset
        };
        let keys_in_block = if b + 1 < self.metadata.block_count {
            BLOCK_KEYS
        } else {
            self.metadata.key_count - b * BLOCK_KEYS
        };

        let mut pos = block_start;
        let mut cur_syls = Vec::with_capacity(16);
        let syl_count = self.metadata.syllable_count;
        for k_in_blk in 0..keys_in_block {
            if k_in_blk == 0 {
                let klen = *data.get(pos).ok_or_else(|| invalid("v5 block k0 eof"))? as usize;
                pos = pos.checked_add(1).ok_or_else(|| invalid("v5 pos overflow"))?;
                cur_syls.clear();
                for _ in 0..klen {
                    let sid = read_varint_u32(data, &mut pos)? as usize;
                    if sid >= syl_count {
                        return Err(invalid("v5 block syllable id out of range"));
                    }
                    cur_syls.push(sid as u16);
                }
            } else {
                let lcp = *data.get(pos).ok_or_else(|| invalid("v5 block lcp eof"))? as usize;
                let suffix_len = *data
                    .get(pos.checked_add(1).ok_or_else(|| invalid("v5 pos overflow"))?)
                    .ok_or_else(|| invalid("v5 block suflen eof"))?
                    as usize;
                pos = pos.checked_add(2).ok_or_else(|| invalid("v5 pos overflow"))?;
                if lcp > cur_syls.len() {
                    return Err(invalid("v5 invalid lcp in block"));
                }
                cur_syls.truncate(lcp);
                for _ in 0..suffix_len {
                    let sid = read_varint_u32(data, &mut pos)? as usize;
                    if sid >= syl_count {
                        return Err(invalid("v5 block syllable id out of range"));
                    }
                    cur_syls.push(sid as u16);
                }
            }
            let entry_count = read_varint_u32(data, &mut pos)? as usize;
            let payload_len = read_varint_u32(data, &mut pos)? as usize;
            let payload_end = pos
                .checked_add(payload_len)
                .ok_or_else(|| invalid("v5 payload end overflow"))?;
            if payload_end > block_end {
                return Err(invalid("v5 payload exceeds block boundary"));
            }

            match cur_syls.as_slice().cmp(wanted_ids) {
                Ordering::Equal => return Ok(Some((pos, payload_end, entry_count))),
                Ordering::Greater => return Ok(None),
                Ordering::Less => pos = payload_end,
            }
        }
        Ok(None)
    }

    pub fn for_each_key(
        &self,
        data: &[u8],
        f: &mut dyn FnMut(&str, &[DecodedEntry]) -> io::Result<bool>,
    ) -> io::Result<()> {
        let mut cur_syls = Vec::with_capacity(16);
        let mut key_buf = String::with_capacity(64);
        let syl_count = self.metadata.syllable_count;
        for b in 0..self.metadata.block_count {
            let block_start = self.metadata.blocks_offset + self.block_offsets[b] as usize;
            let block_end = if b + 1 < self.metadata.block_count {
                self.metadata.blocks_offset + self.block_offsets[b + 1] as usize
            } else {
                self.metadata.block_dir_offset
            };
            let keys_in_block = if b + 1 < self.metadata.block_count {
                BLOCK_KEYS
            } else {
                self.metadata.key_count - b * BLOCK_KEYS
            };
            let mut pos = block_start;
            for k_in_blk in 0..keys_in_block {
                if k_in_blk == 0 {
                    let klen = *data.get(pos).ok_or_else(|| invalid("v5 block k0 eof"))? as usize;
                    pos = pos.checked_add(1).ok_or_else(|| invalid("v5 pos overflow"))?;
                    cur_syls.clear();
                    for _ in 0..klen {
                        let sid = read_varint_u32(data, &mut pos)? as usize;
                        if sid >= syl_count {
                            return Err(invalid("v5 block syllable id out of range"));
                        }
                        cur_syls.push(sid as u16);
                    }
                } else {
                    let lcp = *data.get(pos).ok_or_else(|| invalid("v5 block lcp eof"))? as usize;
                    let suffix_len = *data
                        .get(pos.checked_add(1).ok_or_else(|| invalid("v5 pos overflow"))?)
                        .ok_or_else(|| invalid("v5 block suflen eof"))?
                        as usize;
                    pos = pos.checked_add(2).ok_or_else(|| invalid("v5 pos overflow"))?;
                    if lcp > cur_syls.len() {
                        return Err(invalid("v5 invalid lcp in block"));
                    }
                    cur_syls.truncate(lcp);
                    for _ in 0..suffix_len {
                        let sid = read_varint_u32(data, &mut pos)? as usize;
                        if sid >= syl_count {
                            return Err(invalid("v5 block syllable id out of range"));
                        }
                        cur_syls.push(sid as u16);
                    }
                }
                let entry_count = read_varint_u32(data, &mut pos)? as usize;
                let payload_len = read_varint_u32(data, &mut pos)? as usize;
                let payload_end = pos
                    .checked_add(payload_len)
                    .ok_or_else(|| invalid("v5 payload end overflow"))?;
                if payload_end > block_end {
                    return Err(invalid("v5 payload exceeds block boundary"));
                }
                let entries = self.decode_entries(&data[pos..payload_end], &cur_syls, entry_count, entry_count)?;
                key_buf.clear();
                for (i, &sid) in cur_syls.iter().enumerate() {
                    if i > 0 {
                        key_buf.push(' ');
                    }
                    key_buf.push_str(&self.syllables[usize::from(sid)]);
                }
                if !f(&key_buf, &entries)? {
                    return Ok(());
                }
                pos = payload_end;
            }
        }
        Ok(())
    }

    fn decode_entries(
        &self,
        payload: &[u8],
        syls: &[u16],
        entry_count: usize,
        limit: usize,
    ) -> io::Result<Vec<DecodedEntry>> {
        if entry_count > payload.len() {
            return Err(invalid("v5 entry_count exceeds payload length"));
        }
        let take = entry_count.min(limit);
        let mut out = Vec::with_capacity(take);
        let mut pos = 0_usize;
        let mut prev_q = 0_u32;
        for idx in 0..take {
            let meta = *payload
                .get(pos)
                .ok_or_else(|| invalid("v5 entry meta eof"))?;
            pos += 1;
            let trusted = (meta & 1) != 0;
            let huffman_aligned = (meta & 2) != 0;
            let cur_q = if idx == 0 {
                let b0 = *payload.get(pos).ok_or_else(|| invalid("v5 q0 eof"))? as u32;
                let b1 = *payload.get(pos + 1).ok_or_else(|| invalid("v5 q1 eof"))? as u32;
                let b2 = *payload.get(pos + 2).ok_or_else(|| invalid("v5 q2 eof"))? as u32;
                pos += 3;
                b0 | (b1 << 8) | (b2 << 16)
            } else {
                let delta = read_varint_u32(payload, &mut pos)?;
                prev_q.saturating_sub(delta)
            };
            prev_q = cur_q;

            let term = if huffman_aligned {
                let mut br = BitReader::new(&payload[pos..]);
                let mut s = String::with_capacity(syls.len() * 3);
                for &sid in syls {
                    let huff = self
                        .huffmans
                        .get(usize::from(sid))
                        .ok_or_else(|| invalid("v5 huffman sid out of range"))?;
                    let ch = huff.decode_char(&mut br)?;
                    s.push(ch);
                }
                pos += br.consumed_bytes();
                s
            } else {
                let blen = read_varint_u32(payload, &mut pos)? as usize;
                let end = pos
                    .checked_add(blen)
                    .ok_or_else(|| invalid("v5 raw term end overflow"))?;
                let raw = payload
                    .get(pos..end)
                    .ok_or_else(|| invalid("v5 raw term eof"))?;
                pos = end;
                std::str::from_utf8(raw)
                    .map_err(|_| invalid("v5 non-utf8 raw term"))?
                    .to_owned()
            };

            out.push(DecodedEntry {
                term,
                weight: dequantize_weight(cur_q),
                trusted_for_correction: trusted,
            });
        }
        Ok(out)
    }
}

pub(crate) fn encode_v5(entries: &[SourceEntry]) -> io::Result<Vec<u8>> {
    encode_v5_impl(
        entries.iter().map(|e| (e, LexiconLayerRole::Trusted)),
        entries.len(),
    )
}

pub(crate) fn encode_layered_v5(entries: &[LayeredSourceEntry]) -> io::Result<Vec<u8>> {
    encode_v5_impl(
        entries.iter().map(|e| (&e.entry, e.role)),
        entries.len(),
    )
}

pub(crate) fn encode_v5_impl<'a>(
    entries: impl IntoIterator<Item = (&'a SourceEntry, LexiconLayerRole)>,
    source_entry_count: usize,
) -> io::Result<Vec<u8>> {
    if source_entry_count == 0 {
        return Err(invalid("cannot compile an empty v5 lexicon"));
    }
    if source_entry_count > MAX_ENTRIES {
        return Err(invalid("source entry count exceeds limit"));
    }

    let mut merged = BTreeMap::<(String, String), (f32, bool)>::new();
    for (entry, role) in entries {
        validate_term(&entry.term)?;
        if !entry.weight.is_finite() || entry.weight.is_sign_negative() {
            return Err(invalid("source entry weight must be finite and non-negative"));
        }
        let reading = normalize_reading(&entry.pinyin)
            .map_err(|e| invalid(format!("invalid pinyin: {e}")))?
            .join(" ");
        if reading.len() > MAX_KEY_BYTES {
            return Err(invalid("source pinyin key exceeds size limit"));
        }
        merged
            .entry((reading, entry.term.clone()))
            .and_modify(|(weight, trusted)| match (*trusted, role.is_trusted()) {
                (true, true) | (false, false) => *weight = weight.max(entry.weight),
                (true, false) => {}
                (false, true) => {
                    *weight = entry.weight;
                    *trusted = true;
                }
            })
            .or_insert((entry.weight, role.is_trusted()));
    }
    if merged.len() > MAX_ENTRIES {
        return Err(invalid("compiled entry count exceeds limit"));
    }

    let mut syllables_set = std::collections::BTreeSet::<String>::new();
    let mut stable_ids = HashMap::<u64, (String, String)>::new();
    let mut raw_groups = BTreeMap::<String, Vec<(String, f32, bool)>>::new();
    let mut max_key_syllables = 0_usize;

    for ((reading, term), (weight, trusted)) in merged {
        let reading_syls = normalize_reading(&reading)
            .map_err(|e| invalid(format!("invalid pinyin: {e}")))?;
        max_key_syllables = max_key_syllables.max(reading_syls.len());
        for s in reading_syls {
            syllables_set.insert(s);
        }
        let stable_id = stable_candidate_id(&term, &reading);
        if let Some((pt, pr)) = stable_ids.insert(stable_id, (term.clone(), reading.clone()))
            && (pt != term || pr != reading)
        {
            return Err(invalid("stable ID collision"));
        }
        raw_groups.entry(reading).or_default().push((term, weight, trusted));
    }

    let syllables: Vec<String> = syllables_set.into_iter().collect();
    if raw_groups.len() > MAX_KEYS || syllables.len() > MAX_SYLLABLE_TABLE {
        return Err(invalid("key or syllable count exceeds v5 limits"));
    }
    let syl_to_id: HashMap<&str, u16> = syllables
        .iter()
        .enumerate()
        .map(|(i, s)| (s.as_str(), i as u16))
        .collect();

    type KeyedEntries = Vec<(Vec<u16>, Vec<(String, f32, bool)>)>;
    // Re-index groups by &[u16] syllable IDs and compute character statistics per syllable
    let mut char_freqs: Vec<HashMap<char, u64>> = vec![HashMap::new(); syllables.len()];
    let mut keys_vec: KeyedEntries = Vec::with_capacity(raw_groups.len());
    let mut entry_count = 0_usize;

    for (reading, mut vals) in raw_groups {
        vals.sort_by(|l, r| candidate_order(l.1, &l.0, r.1, &r.0));
        entry_count += vals.len();
        let syl_ids: Vec<u16> = reading
            .split_ascii_whitespace()
            .map(|s| syl_to_id[s])
            .collect();
        for (term, _, _) in &vals {
            if term.chars().count() == syl_ids.len() {
                for (pos, ch) in term.chars().enumerate() {
                    *char_freqs[usize::from(syl_ids[pos])].entry(ch).or_default() += 1;
                }
            }
        }
        keys_vec.push((syl_ids, vals));
    }
    keys_vec.sort_by(|a, b| a.0.cmp(&b.0));

    let mut huffmans = Vec::with_capacity(syllables.len());
    for cf in &char_freqs {
        let vec_cf: Vec<(char, u64)> = cf.iter().map(|(&c, &f)| (c, f)).collect();
        huffmans.push(HuffmanEncoder::build_from_freqs(&vec_cf, 1)?);
    }

    // Build output buffer sections
    let mut out = vec![0_u8; HEADER_LEN_V5];

    let syllables_offset = out.len();
    for s in &syllables {
        let sb = s.as_bytes();
        out.push(sb.len() as u8);
        out.extend_from_slice(sb);
    }

    let huffman_offset = out.len();
    for h in &huffmans {
        out.extend_from_slice(&(h.chars.len() as u16).to_le_bytes());
        for &ch in &h.chars {
            write_varint_u32(&mut out, ch as u32);
        }
        for &len in &h.enc_len {
            out.push(len);
        }
    }

    let blocks_offset = out.len();
    let block_count = keys_vec.len().div_ceil(BLOCK_KEYS);
    let mut block_offsets = Vec::with_capacity(block_count);
    let mut payload_buf = Vec::with_capacity(1024);

    for chunk in keys_vec.chunks(BLOCK_KEYS) {
        block_offsets.push((out.len() - blocks_offset) as u32);
        for (k_idx, (syls, vals)) in chunk.iter().enumerate() {
            if k_idx == 0 {
                out.push(syls.len() as u8);
                for &sid in syls {
                    write_varint_u32(&mut out, u32::from(sid));
                }
            } else {
                let prev = &chunk[k_idx - 1].0;
                let lcp = prev.iter().zip(syls).take_while(|(a, b)| a == b).count().min(255);
                out.push(lcp as u8);
                out.push((syls.len() - lcp) as u8);
                for &sid in &syls[lcp..] {
                    write_varint_u32(&mut out, u32::from(sid));
                }
            }
            write_varint_u32(&mut out, vals.len() as u32);

            payload_buf.clear();
            let mut prev_q = 0_u32;
            for (ei, (term, weight, trusted)) in vals.iter().enumerate() {
                let huffman_aligned = term.chars().count() == syls.len();
                let meta = u8::from(*trusted) | (u8::from(huffman_aligned) << 1);
                payload_buf.push(meta);
                let cur_q = quantize_weight(*weight);
                if ei == 0 {
                    payload_buf.push((cur_q & 0xff) as u8);
                    payload_buf.push(((cur_q >> 8) & 0xff) as u8);
                    payload_buf.push(((cur_q >> 16) & 0xff) as u8);
                } else {
                    write_varint_u32(&mut payload_buf, prev_q - cur_q);
                }
                prev_q = cur_q;

                if huffman_aligned {
                    let mut bw = BitWriter::new();
                    for (pos, ch) in term.chars().enumerate() {
                        huffmans[usize::from(syls[pos])].encode_char(ch, &mut bw);
                    }
                    payload_buf.extend_from_slice(&bw.finish_aligned());
                } else {
                    let tb = term.as_bytes();
                    write_varint_u32(&mut payload_buf, tb.len() as u32);
                    payload_buf.extend_from_slice(tb);
                }
            }
            write_varint_u32(&mut out, payload_buf.len() as u32);
            out.extend_from_slice(&payload_buf);
        }
    }

    let block_dir_offset = out.len();
    for rel in block_offsets {
        out.extend_from_slice(&rel.to_le_bytes());
    }

    if out.len() > MAX_FILE_BYTES {
        return Err(invalid("v5 compiled lexicon exceeds max size"));
    }
    let file_len = out.len() as u64;
    out[..8].copy_from_slice(MAGIC_V5);
    put_u32(&mut out, 8, COMPACT_V5_FORMAT_VERSION);
    put_u32(&mut out, 12, HEADER_LEN_V5 as u32);
    out[16..24].copy_from_slice(&file_len.to_le_bytes());
    put_u32(&mut out, 28, entry_count as u32);
    put_u32(&mut out, 32, keys_vec.len() as u32);
    put_u32(&mut out, 36, syllables.len() as u32);
    put_u32(&mut out, 40, max_key_syllables as u32);
    put_u32(&mut out, 44, block_count as u32);
    put_u32(&mut out, 48, syllables_offset as u32);
    put_u32(&mut out, 52, huffman_offset as u32);
    put_u32(&mut out, 56, blocks_offset as u32);
    put_u32(&mut out, 60, block_dir_offset as u32);
    let checksum = crc32(&out[HEADER_LEN_V5..]);
    put_u32(&mut out, 24, checksum);

    // Self-validate before returning
    let parsed = V5Index::parse_and_validate(&out)?;
    if parsed.metadata.entry_count != entry_count || parsed.metadata.key_count != keys_vec.len() {
        return Err(invalid("v5 self-validation count mismatch"));
    }
    Ok(out)
}

pub(crate) fn write_file(path: &Path, entries: &[SourceEntry]) -> io::Result<()> {
    let bytes = encode_v5(entries)?;
    write_bytes(path, &bytes)
}

pub(crate) fn write_layered_file(path: &Path, entries: &[LayeredSourceEntry]) -> io::Result<()> {
    let bytes = encode_layered_v5(entries)?;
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

fn validate_term(term: &str) -> io::Result<()> {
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

fn read_u16(data: &[u8], offset: usize) -> io::Result<u16> {
    let end = offset.checked_add(2).ok_or_else(|| invalid("v5 read_u16 overflow"))?;
    let b = data
        .get(offset..end)
        .ok_or_else(|| invalid("v5 read_u16 eof"))?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32(data: &[u8], offset: usize) -> io::Result<u32> {
    let end = offset.checked_add(4).ok_or_else(|| invalid("v5 read_u32 overflow"))?;
    let b = data
        .get(offset..end)
        .ok_or_else(|| invalid("v5 read_u32 eof"))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_u64(data: &[u8], offset: usize) -> io::Result<u64> {
    let end = offset.checked_add(8).ok_or_else(|| invalid("v5 read_u64 overflow"))?;
    let b = data
        .get(offset..end)
        .ok_or_else(|| invalid("v5 read_u64 eof"))?;
    Ok(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

fn put_u32(out: &mut [u8], offset: usize, val: u32) {
    out[offset..offset + 4].copy_from_slice(&val.to_le_bytes());
}
