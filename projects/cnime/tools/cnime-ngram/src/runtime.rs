use crate::binary::SentenceReader;
use crate::evaluate::{Section, candidate_order_scores, read_section};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::time::Instant;

const INT8_SHORTLIST_MAGIC: &[u8; 8] = b"CNIMEQS1";
const INT8_SHORTLIST_VERSION: u32 = 1;
const MULTIDOMAIN_FEATURE_SPLIT: usize = 4096;
const NOVEL_RESIDUAL_FEATURE_SPLIT: usize = 8192;
const NOVEL_RESIDUAL_FEATURE_COUNT: usize = 65_535;

#[derive(Clone, Debug, PartialEq)]
pub struct ScoredCandidate {
    pub token: u32,
    pub order_scores: [f32; 5],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
struct ContextKey {
    length: u8,
    tokens: [u32; 4],
}

impl ContextKey {
    fn from_context(context: &[u32]) -> Self {
        let selected = &context[context.len().saturating_sub(4)..];
        let mut tokens = [0_u32; 4];
        tokens[..selected.len()].copy_from_slice(selected);
        Self {
            length: selected.len() as u8,
            tokens,
        }
    }

    fn as_slice(&self) -> &[u32] {
        &self.tokens[..self.length as usize]
    }
}

#[derive(Clone, Debug)]
struct CacheEntry {
    predictions: Vec<ScoredCandidate>,
}

pub struct NgramRuntime {
    sections: Vec<Section>,
    candidate_limit: usize,
    cache_capacity: usize,
    cache: HashMap<ContextKey, CacheEntry>,
    eviction_ring: Vec<ContextKey>,
    next_eviction: usize,
    stats: CacheStats,
}

impl NgramRuntime {
    pub fn load(
        model: &Path,
        maximum_order: usize,
        candidate_limit: usize,
        cache_capacity: usize,
    ) -> io::Result<Self> {
        if !(1..=5).contains(&maximum_order) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "maximum order must be 1..=5",
            ));
        }
        if !(1..=128).contains(&candidate_limit) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "candidate limit must be 1..=128",
            ));
        }
        let mut sections = Vec::new();
        for order in 1..=maximum_order {
            let path = model.join(format!("order-{order}.bin"));
            if !path.is_file() {
                break;
            }
            sections.push(read_section(&path)?);
        }
        if sections.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "model has no order sections",
            ));
        }
        Ok(Self {
            sections,
            candidate_limit,
            cache_capacity,
            cache: HashMap::with_capacity(cache_capacity),
            eviction_ring: Vec::with_capacity(cache_capacity),
            next_eviction: 0,
            stats: CacheStats::default(),
        })
    }

    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    pub fn cache_len(&self) -> usize {
        self.cache.len()
    }

    pub fn predict(&mut self, context: &[u32]) -> Vec<ScoredCandidate> {
        let key = ContextKey::from_context(context);
        if let Some(entry) = self.cache.get(&key) {
            self.stats.hits += 1;
            return entry.predictions.clone();
        }
        self.stats.misses += 1;
        let predictions = self.predict_uncached(key.as_slice());
        if self.cache_capacity > 0 {
            if self.cache.len() >= self.cache_capacity {
                let oldest = self.eviction_ring[self.next_eviction];
                self.cache.remove(&oldest);
                self.eviction_ring[self.next_eviction] = key;
                self.next_eviction = (self.next_eviction + 1) % self.cache_capacity;
                self.stats.evictions += 1;
            } else {
                self.eviction_ring.push(key);
            }
            self.cache.insert(
                key,
                CacheEntry {
                    predictions: predictions.clone(),
                },
            );
        }
        predictions
    }

    pub fn predict_batch(&mut self, contexts: &[Vec<u32>]) -> Vec<Vec<ScoredCandidate>> {
        contexts
            .iter()
            .map(|context| self.predict(context))
            .collect()
    }

    fn predict_uncached(&self, context: &[u32]) -> Vec<ScoredCandidate> {
        candidate_order_scores(&self.sections, context, context.len(), self.candidate_limit)
            .into_iter()
            .map(|(token, order_scores)| ScoredCandidate {
                token,
                order_scores,
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuantizedShortlistCandidate {
    pub token: u32,
    pub features: Vec<i8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Int8ShortlistRanker {
    weights: Vec<i8>,
    weight_scale: f32,
    feature_scale: f32,
    bias: f32,
    feature_schema: u32,
    cross_weight_scale: Option<f32>,
    novel_weight_scale: Option<f32>,
}

impl Int8ShortlistRanker {
    pub fn new(
        weights: Vec<i8>,
        weight_scale: f32,
        feature_scale: f32,
        bias: f32,
    ) -> io::Result<Self> {
        Self::new_with_schema(weights, weight_scale, feature_scale, bias, 0)
    }

    pub fn new_with_schema(
        weights: Vec<i8>,
        weight_scale: f32,
        feature_scale: f32,
        bias: f32,
        feature_schema: u32,
    ) -> io::Result<Self> {
        Self::new_with_schema_and_novel_scale(
            weights,
            weight_scale,
            feature_scale,
            bias,
            feature_schema,
            None,
        )
    }

    pub fn new_with_schema_and_novel_scale(
        weights: Vec<i8>,
        weight_scale: f32,
        feature_scale: f32,
        bias: f32,
        feature_schema: u32,
        novel_weight_scale: Option<f32>,
    ) -> io::Result<Self> {
        let (bias, cross_weight_scale) = if feature_schema == 0 {
            (bias, None)
        } else {
            (0.0, Some(bias))
        };
        if weights.is_empty()
            || feature_schema > 2
            || !weight_scale.is_finite()
            || weight_scale <= 0.0
            || !feature_scale.is_finite()
            || feature_scale <= 0.0
            || !bias.is_finite()
            || cross_weight_scale.is_some_and(|value| !value.is_finite() || value <= 0.0)
            || (feature_schema == 1 && weights.len() <= MULTIDOMAIN_FEATURE_SPLIT)
            || (feature_schema == 2
                && (weights.len() != NOVEL_RESIDUAL_FEATURE_COUNT
                    || novel_weight_scale.is_none_or(|value| !value.is_finite() || value <= 0.0)))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid INT8 shortlist ranker parameters",
            ));
        }
        Ok(Self {
            weights,
            weight_scale,
            feature_scale,
            bias,
            feature_schema,
            cross_weight_scale,
            novel_weight_scale,
        })
    }

    pub fn feature_count(&self) -> usize {
        self.weights.len()
    }

    pub fn feature_schema(&self) -> u32 {
        self.feature_schema
    }

    pub fn score(&self, features: &[i8]) -> io::Result<f32> {
        if features.len() != self.weights.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "INT8 shortlist feature width mismatch",
            ));
        }
        let (legacy, cross, novel) = self.weights.iter().zip(features).enumerate().fold(
            (0_i32, 0_i32, 0_i32),
            |(legacy, cross, novel), (index, values)| {
                let product = i32::from(*values.0) * i32::from(*values.1);
                if self.feature_schema >= 2 && index >= NOVEL_RESIDUAL_FEATURE_SPLIT {
                    (legacy, cross, novel + product)
                } else if self.feature_schema >= 1 && index >= MULTIDOMAIN_FEATURE_SPLIT {
                    (legacy, cross + product, novel)
                } else {
                    (legacy + product, cross, novel)
                }
            },
        );
        Ok(self.bias
            + legacy as f32 * self.weight_scale * self.feature_scale
            + cross as f32
                * self.cross_weight_scale.unwrap_or(self.weight_scale)
                * self.feature_scale
            + novel as f32
                * self.novel_weight_scale.unwrap_or(self.weight_scale)
                * self.feature_scale)
    }

    pub fn score_sparse(&self, features: &[(u16, i8)]) -> io::Result<f32> {
        let mut legacy = 0_i32;
        let mut cross = 0_i32;
        let mut novel = 0_i32;
        for (index, value) in features {
            let weight = self.weights.get(usize::from(*index)).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "INT8 shortlist sparse feature index is out of bounds",
                )
            })?;
            let product = i32::from(*weight) * i32::from(*value);
            if self.feature_schema >= 2 && usize::from(*index) >= NOVEL_RESIDUAL_FEATURE_SPLIT {
                novel += product;
            } else if self.feature_schema >= 1 && usize::from(*index) >= MULTIDOMAIN_FEATURE_SPLIT {
                cross += product;
            } else {
                legacy += product;
            }
        }
        Ok(self.bias
            + legacy as f32 * self.weight_scale * self.feature_scale
            + cross as f32
                * self.cross_weight_scale.unwrap_or(self.weight_scale)
                * self.feature_scale
            + novel as f32
                * self.novel_weight_scale.unwrap_or(self.weight_scale)
                * self.feature_scale)
    }

    pub fn score_sparse_cross(&self, features: &[(u16, i8)]) -> io::Result<f32> {
        if self.feature_schema < 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cross score requires the multi-domain feature schema",
            ));
        }
        let mut cross = 0_i32;
        let mut novel = 0_i32;
        for (index, value) in features {
            if usize::from(*index) < MULTIDOMAIN_FEATURE_SPLIT {
                continue;
            }
            let weight = self.weights.get(usize::from(*index)).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "INT8 shortlist sparse feature index is out of bounds",
                )
            })?;
            let product = i32::from(*weight) * i32::from(*value);
            if self.feature_schema >= 2 && usize::from(*index) >= NOVEL_RESIDUAL_FEATURE_SPLIT {
                novel += product;
            } else {
                cross += product;
            }
        }
        Ok(
            cross as f32
                * self.cross_weight_scale.unwrap_or(self.weight_scale)
                * self.feature_scale
                + novel as f32
                    * self.novel_weight_scale.unwrap_or(self.weight_scale)
                    * self.feature_scale,
        )
    }

    pub fn score_sparse_cross_base(&self, features: &[(u16, i8)]) -> io::Result<f32> {
        if self.feature_schema < 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cross score requires the multi-domain feature schema",
            ));
        }
        let mut cross = 0_i32;
        for (index, value) in features {
            let index = usize::from(*index);
            if !(MULTIDOMAIN_FEATURE_SPLIT..NOVEL_RESIDUAL_FEATURE_SPLIT).contains(&index) {
                continue;
            }
            let weight = self.weights.get(index).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "INT8 shortlist sparse feature index is out of bounds",
                )
            })?;
            cross += i32::from(*weight) * i32::from(*value);
        }
        Ok(
            cross as f32
                * self.cross_weight_scale.unwrap_or(self.weight_scale)
                * self.feature_scale,
        )
    }

    pub fn score_sparse_novel(&self, features: &[(u16, i8)]) -> io::Result<f32> {
        if self.feature_schema < 2 {
            return Ok(0.0);
        }
        let mut novel = 0_i32;
        for (index, value) in features {
            let index = usize::from(*index);
            if index < NOVEL_RESIDUAL_FEATURE_SPLIT {
                continue;
            }
            let weight = self.weights.get(index).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "INT8 shortlist sparse feature index is out of bounds",
                )
            })?;
            novel += i32::from(*weight) * i32::from(*value);
        }
        Ok(
            novel as f32
                * self.novel_weight_scale.unwrap_or(self.weight_scale)
                * self.feature_scale,
        )
    }

    pub fn score_sparse_without_novel(&self, features: &[(u16, i8)]) -> io::Result<f32> {
        if self.feature_schema < 2 {
            return self.score_sparse(features);
        }
        self.score_sparse(
            &features
                .iter()
                .copied()
                .filter(|(index, _)| usize::from(*index) < NOVEL_RESIDUAL_FEATURE_SPLIT)
                .collect::<Vec<_>>(),
        )
    }

    pub fn rank(
        &self,
        candidates: &[QuantizedShortlistCandidate],
        limit: usize,
    ) -> io::Result<Vec<(u32, f32)>> {
        if limit == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "INT8 shortlist rank limit must be positive",
            ));
        }
        let mut scored = candidates
            .iter()
            .map(|candidate| Ok((candidate.token, self.score(&candidate.features)?)))
            .collect::<io::Result<Vec<_>>>()?;
        scored.sort_unstable_by(|left, right| {
            right
                .1
                .partial_cmp(&left.1)
                .unwrap_or(Ordering::Equal)
                .then_with(|| left.0.cmp(&right.0))
        });
        scored.truncate(limit);
        Ok(scored)
    }

    pub fn rank_batch(
        &self,
        batches: &[Vec<QuantizedShortlistCandidate>],
        limit: usize,
    ) -> io::Result<Vec<Vec<(u32, f32)>>> {
        batches
            .iter()
            .map(|candidates| self.rank(candidates, limit))
            .collect()
    }

    pub fn write(&self, path: &Path) -> io::Result<()> {
        let mut writer = BufWriter::new(File::create(path)?);
        writer.write_all(INT8_SHORTLIST_MAGIC)?;
        writer.write_all(&INT8_SHORTLIST_VERSION.to_le_bytes())?;
        writer.write_all(&(self.weights.len() as u32).to_le_bytes())?;
        writer.write_all(&self.weight_scale.to_le_bytes())?;
        writer.write_all(&self.feature_scale.to_le_bytes())?;
        writer.write_all(&self.cross_weight_scale.unwrap_or(self.bias).to_le_bytes())?;
        writer.write_all(&self.feature_schema.to_le_bytes())?;
        if self.feature_schema >= 2 {
            writer.write_all(
                &self
                    .novel_weight_scale
                    .expect("schema-2 ranker must have a novel scale")
                    .to_le_bytes(),
            )?;
        }
        writer.write_all(
            &self
                .weights
                .iter()
                .map(|value| *value as u8)
                .collect::<Vec<_>>(),
        )?;
        writer.flush()
    }

    pub fn read(path: &Path) -> io::Result<Self> {
        let mut reader = BufReader::new(File::open(path)?);
        let mut magic = [0_u8; 8];
        reader.read_exact(&mut magic)?;
        if &magic != INT8_SHORTLIST_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid INT8 shortlist magic",
            ));
        }
        let version = read_u32(&mut reader)?;
        if version != INT8_SHORTLIST_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported INT8 shortlist version",
            ));
        }
        let feature_count = read_u32(&mut reader)? as usize;
        let weight_scale = read_f32(&mut reader)?;
        let feature_scale = read_f32(&mut reader)?;
        let bias = read_f32(&mut reader)?;
        let feature_schema = read_u32(&mut reader)?;
        if feature_schema > 2 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported INT8 shortlist feature schema",
            ));
        }
        let novel_weight_scale = if feature_schema >= 2 {
            Some(read_f32(&mut reader)?)
        } else {
            None
        };
        let mut raw = vec![0_u8; feature_count];
        reader.read_exact(&mut raw)?;
        let mut trailing = [0_u8; 1];
        if reader.read(&mut trailing)? != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "INT8 shortlist model has trailing bytes",
            ));
        }
        Self::new_with_schema_and_novel_scale(
            raw.into_iter().map(|value| value as i8).collect(),
            weight_scale,
            feature_scale,
            bias,
            feature_schema,
            novel_weight_scale,
        )
    }
}

fn read_u32(reader: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0_u8; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_f32(reader: &mut impl Read) -> io::Result<f32> {
    let mut bytes = [0_u8; 4];
    reader.read_exact(&mut bytes)?;
    Ok(f32::from_le_bytes(bytes))
}

fn checksum(predictions: &[Vec<ScoredCandidate>]) -> u64 {
    let mut result = 0xcbf29ce484222325_u64;
    for batch in predictions {
        for candidate in batch {
            result ^= u64::from(candidate.token);
            result = result.wrapping_mul(0x100000001b3);
            for score in candidate.order_scores {
                result ^= u64::from(score.to_bits());
                result = result.wrapping_mul(0x100000001b3);
            }
        }
    }
    result
}

pub fn benchmark(
    model: &Path,
    encoded: &Path,
    output: &Path,
    maximum_order: usize,
    maximum_cases: usize,
    candidate_limit: usize,
    batch_size: usize,
    cache_capacity: usize,
) -> io::Result<()> {
    if maximum_cases == 0 || batch_size == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "runtime benchmark bounds must be positive",
        ));
    }
    let mut reader = SentenceReader::open(encoded)?;
    let mut contexts = Vec::with_capacity(maximum_cases);
    'sentences: while let Some(sentence) = reader.next_sentence()? {
        for position in 1..sentence.len() {
            if sentence[position] <= 2 {
                continue;
            }
            contexts.push(sentence[position.saturating_sub(4)..position].to_vec());
            if contexts.len() == maximum_cases {
                break 'sentences;
            }
        }
    }
    if contexts.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "runtime benchmark found no cases",
        ));
    }
    let mut runtime = NgramRuntime::load(model, maximum_order, candidate_limit, cache_capacity)?;
    let cold_started = Instant::now();
    let mut cold_predictions = Vec::with_capacity(contexts.len());
    for batch in contexts.chunks(batch_size) {
        cold_predictions.extend(runtime.predict_batch(batch));
    }
    let cold_seconds = cold_started.elapsed().as_secs_f64();
    let cold_stats = runtime.stats();
    let cold_checksum = checksum(&cold_predictions);

    let warm_started = Instant::now();
    let mut warm_predictions = Vec::with_capacity(contexts.len());
    for batch in contexts.chunks(batch_size) {
        warm_predictions.extend(runtime.predict_batch(batch));
    }
    let warm_seconds = warm_started.elapsed().as_secs_f64();
    let final_stats = runtime.stats();
    let warm_checksum = checksum(&warm_predictions);
    if cold_predictions != warm_predictions {
        return Err(io::Error::other(
            "cached runtime predictions differ from cold predictions",
        ));
    }
    let warm_hits = final_stats.hits.saturating_sub(cold_stats.hits);
    let warm_misses = final_stats.misses.saturating_sub(cold_stats.misses);
    let cases = contexts.len() as f64;
    let mut writer = BufWriter::new(File::create(output)?);
    writeln!(writer, "{{")?;
    writeln!(writer, "  \"schema\":\"cnime-ngram-runtime-benchmark-v1\",")?;
    writeln!(writer, "  \"milestone\":\"M0.8/Q1.5-R2-04\",")?;
    writeln!(writer, "  \"cases\":{},", contexts.len())?;
    writeln!(writer, "  \"batch_size\":{batch_size},")?;
    writeln!(writer, "  \"candidate_limit\":{candidate_limit},")?;
    writeln!(writer, "  \"cache_capacity\":{cache_capacity},")?;
    writeln!(writer, "  \"cache_entries\":{},", runtime.cache_len())?;
    writeln!(writer, "  \"cold_seconds\":{cold_seconds:.9},")?;
    writeln!(
        writer,
        "  \"cold_queries_per_second\":{:.3},",
        cases / cold_seconds
    )?;
    writeln!(writer, "  \"cold_hits\":{},", cold_stats.hits)?;
    writeln!(writer, "  \"cold_misses\":{},", cold_stats.misses)?;
    writeln!(writer, "  \"warm_seconds\":{warm_seconds:.9},")?;
    writeln!(
        writer,
        "  \"warm_queries_per_second\":{:.3},",
        cases / warm_seconds
    )?;
    writeln!(writer, "  \"warm_hits\":{warm_hits},")?;
    writeln!(writer, "  \"warm_misses\":{warm_misses},")?;
    writeln!(writer, "  \"cold_checksum\":\"{cold_checksum:016x}\",")?;
    writeln!(writer, "  \"warm_checksum\":\"{warm_checksum:016x}\",")?;
    writeln!(writer, "  \"correctness_match\":true")?;
    writeln!(writer, "}}")?;
    writer.flush()?;
    println!(
        "runtime cases={} cold={:.1} q/s warm={:.1} q/s warm_hits={} warm_misses={}",
        contexts.len(),
        cases / cold_seconds,
        cases / warm_seconds,
        warm_hits,
        warm_misses
    );
    Ok(())
}

pub fn benchmark_int8_shortlist(
    model_output: &Path,
    output: &Path,
    cases: usize,
    candidates_per_case: usize,
    feature_count: usize,
    rank_limit: usize,
) -> io::Result<()> {
    if cases == 0
        || candidates_per_case == 0
        || feature_count == 0
        || rank_limit == 0
        || rank_limit > candidates_per_case
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid INT8 shortlist benchmark bounds",
        ));
    }
    let mut state = 0x6a09e667f3bcc909_u64;
    let mut next_i8 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        ((state >> 56) as u8 % 255) as i16 - 127
    };
    let weights = (0..feature_count)
        .map(|_| next_i8() as i8)
        .collect::<Vec<_>>();
    let ranker = Int8ShortlistRanker::new(weights, 1.0 / 64.0, 1.0 / 64.0, 0.125)?;
    ranker.write(model_output)?;
    let ranker = Int8ShortlistRanker::read(model_output)?;
    if ranker.feature_count() != feature_count {
        return Err(io::Error::other(
            "INT8 shortlist feature count changed after round trip",
        ));
    }

    let mut inputs = Vec::with_capacity(cases);
    for case_index in 0..cases {
        let mut candidates = Vec::with_capacity(candidates_per_case);
        for candidate_index in 0..candidates_per_case {
            candidates.push(QuantizedShortlistCandidate {
                token: (case_index * candidates_per_case + candidate_index) as u32 + 3,
                features: (0..feature_count).map(|_| next_i8() as i8).collect(),
            });
        }
        inputs.push(candidates);
    }
    let started = Instant::now();
    let ranked = ranker.rank_batch(&inputs, rank_limit)?;
    let seconds = started.elapsed().as_secs_f64();
    let scalar = ranker.rank(&inputs[0], rank_limit)?;
    if ranked.first() != Some(&scalar) {
        return Err(io::Error::other(
            "INT8 shortlist batch output differs from scalar output",
        ));
    }
    let mut output_checksum = 0xcbf29ce484222325_u64;
    for values in &ranked {
        for (token, score) in values {
            output_checksum ^= u64::from(*token);
            output_checksum = output_checksum.wrapping_mul(0x100000001b3);
            output_checksum ^= u64::from(score.to_bits());
            output_checksum = output_checksum.wrapping_mul(0x100000001b3);
        }
    }
    let candidate_count = (cases * candidates_per_case) as f64;
    let model_bytes = model_output.metadata()?.len();
    let mut writer = BufWriter::new(File::create(output)?);
    writeln!(writer, "{{")?;
    writeln!(
        writer,
        "  \"schema\":\"cnime-int8-shortlist-benchmark-v1\","
    )?;
    writeln!(writer, "  \"milestone\":\"M0.8/Q1.5-R2-04\",")?;
    writeln!(writer, "  \"research_fixture\":true,")?;
    writeln!(writer, "  \"product_candidate\":false,")?;
    writeln!(writer, "  \"cases\":{cases},")?;
    writeln!(writer, "  \"candidates_per_case\":{candidates_per_case},")?;
    writeln!(writer, "  \"feature_count\":{feature_count},")?;
    writeln!(writer, "  \"rank_limit\":{rank_limit},")?;
    writeln!(writer, "  \"model_bytes\":{model_bytes},")?;
    writeln!(writer, "  \"seconds\":{seconds:.9},")?;
    writeln!(
        writer,
        "  \"cases_per_second\":{:.3},",
        cases as f64 / seconds
    )?;
    writeln!(
        writer,
        "  \"candidates_per_second\":{:.3},",
        candidate_count / seconds
    )?;
    writeln!(
        writer,
        "  \"mean_microseconds_per_case\":{:.6},",
        seconds * 1_000_000.0 / cases as f64
    )?;
    writeln!(writer, "  \"checksum\":\"{output_checksum:016x}\",")?;
    writeln!(writer, "  \"scalar_batch_match\":true")?;
    writeln!(writer, "}}")?;
    writer.flush()?;
    println!(
        "int8 shortlist cases={} candidates={} features={} {:.1} candidates/s",
        cases,
        candidates_per_case,
        feature_count,
        candidate_count / seconds
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::fs;

    #[test]
    fn context_key_keeps_only_the_latest_four_tokens() {
        let key = ContextKey::from_context(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(key.as_slice(), &[3, 4, 5, 6]);
    }

    #[test]
    fn int8_ranker_scores_ranks_and_round_trips() {
        let ranker = Int8ShortlistRanker::new(vec![2, -1], 0.5, 0.25, 0.75).unwrap();
        let candidates = vec![
            QuantizedShortlistCandidate {
                token: 7,
                features: vec![4, 1],
            },
            QuantizedShortlistCandidate {
                token: 3,
                features: vec![1, 3],
            },
        ];
        let ranked = ranker.rank(&candidates, 2).unwrap();
        assert_eq!(ranked[0].0, 7);
        assert!(ranked[0].1 > ranked[1].1);

        let path = env::temp_dir().join(format!(
            "cnime-int8-shortlist-{}-{}.bin",
            std::process::id(),
            ranker.feature_count()
        ));
        ranker.write(&path).unwrap();
        let loaded = Int8ShortlistRanker::read(&path).unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(loaded, ranker);
        assert_eq!(loaded.rank_batch(&[candidates], 1).unwrap()[0][0].0, 7);
        assert_eq!(
            loaded.score_sparse(&[(0, 4), (1, 1)]).unwrap(),
            loaded.score(&[4, 1]).unwrap()
        );
    }

    #[test]
    fn int8_ranker_preserves_multidomain_feature_schema() {
        let mut weights = vec![0; 4097];
        weights[0] = 3;
        weights[4096] = -2;
        let ranker = Int8ShortlistRanker::new_with_schema(weights, 0.5, 0.25, 0.125, 1).unwrap();
        let path = env::temp_dir().join(format!(
            "cnime-int8-shortlist-schema-{}-{}.bin",
            std::process::id(),
            ranker.feature_count()
        ));
        ranker.write(&path).unwrap();
        let loaded = Int8ShortlistRanker::read(&path).unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(loaded.feature_schema(), 1);
        assert_eq!(loaded, ranker);
        assert_eq!(loaded.score_sparse(&[(0, 4), (4096, 8)]).unwrap(), 1.0);
        assert_eq!(
            loaded.score_sparse_cross(&[(0, 4), (4096, 8)]).unwrap(),
            -0.5
        );
    }

    #[test]
    fn schema_two_round_trip_can_exclude_novel_residuals() {
        let mut weights = vec![0; NOVEL_RESIDUAL_FEATURE_COUNT];
        weights[0] = 3;
        weights[4096] = -2;
        weights[8192] = 5;
        let ranker = Int8ShortlistRanker::new_with_schema_and_novel_scale(
            weights,
            0.5,
            0.25,
            0.125,
            2,
            Some(0.01),
        )
        .unwrap();
        let path = env::temp_dir().join(format!(
            "cnime-int8-shortlist-schema2-{}-{}.bin",
            std::process::id(),
            ranker.feature_count()
        ));
        ranker.write(&path).unwrap();
        let loaded = Int8ShortlistRanker::read(&path).unwrap();
        fs::remove_file(path).unwrap();
        let features = [(0, 4), (4096, 8), (8192, 10)];
        assert_eq!(loaded, ranker);
        assert_eq!(loaded.score_sparse_without_novel(&features).unwrap(), 1.0);
        assert_eq!(loaded.score_sparse_cross(&features).unwrap(), -0.375);
    }
}
