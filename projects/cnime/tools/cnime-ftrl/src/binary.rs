use crate::Model;
use std::fs;
use std::io;
use std::path::Path;

const MAGIC: &[u8; 8] = b"CNIMEFTR";
const VERSION: u32 = 1;
/// Same weights as version 1, stored as a presence bitmap over the hashed dimension followed by
/// the f32 weights in index order. Most indices of a trained model are non-zero (about 83%), so
/// the bitmap costs far less than a 32-bit index per weight; reading it back yields the identical
/// (index, weight) list (docs/127).
const COMPACT_VERSION: u32 = 2;
pub const FEATURE_SCHEMA_V1: u32 = 2;
pub const FEATURE_SCHEMA_V2: u32 = 3;
pub const FEATURE_SCHEMA_V3: u32 = 4;
const HEADER_LEN: usize = 8 + 4 + 4;
const MAX_MODEL_BYTES: usize = 128 * 1024 * 1024;
const MAX_DIMENSION: usize = 1 << 22;

pub fn write(path: &Path, model: &Model) -> io::Result<()> {
    if model.dimension == 0 || model.dimension > MAX_DIMENSION {
        return Err(invalid("model dimension is outside the supported range"));
    }
    let mut payload = Vec::with_capacity(12 + model.weights.len() * 8);
    payload.extend_from_slice(&(model.dimension as u32).to_le_bytes());
    if !matches!(
        model.feature_schema,
        FEATURE_SCHEMA_V1 | FEATURE_SCHEMA_V2 | FEATURE_SCHEMA_V3
    ) {
        return Err(invalid("model feature schema is unsupported"));
    }
    payload.extend_from_slice(&model.feature_schema.to_le_bytes());
    payload.extend_from_slice(&(model.weights.len() as u32).to_le_bytes());
    let mut previous = None;
    for (index, weight) in &model.weights {
        if *index as usize >= model.dimension || !weight.is_finite() {
            return Err(invalid("model contains invalid index or weight"));
        }
        if previous.is_some_and(|value| value >= *index) {
            return Err(invalid("model weight indices must be strictly increasing"));
        }
        previous = Some(*index);
        payload.extend_from_slice(&index.to_le_bytes());
        payload.extend_from_slice(&weight.to_le_bytes());
    }
    if HEADER_LEN + payload.len() > MAX_MODEL_BYTES {
        return Err(invalid("model exceeds size limit"));
    }
    let mut output = Vec::with_capacity(HEADER_LEN + payload.len());
    output.extend_from_slice(MAGIC);
    output.extend_from_slice(&VERSION.to_le_bytes());
    output.extend_from_slice(&crc32(&payload).to_le_bytes());
    output.extend_from_slice(&payload);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, output)
}

/// Writes the version-2 layout: header fields as version 1, then the presence bitmap
/// (`dimension` bits, least significant bit first) and the weights of the set bits.
pub fn write_compact(path: &Path, model: &Model) -> io::Result<()> {
    if model.dimension == 0 || model.dimension > MAX_DIMENSION {
        return Err(invalid("model dimension is outside the supported range"));
    }
    if !matches!(
        model.feature_schema,
        FEATURE_SCHEMA_V1 | FEATURE_SCHEMA_V2 | FEATURE_SCHEMA_V3
    ) {
        return Err(invalid("model feature schema is unsupported"));
    }
    let mut bitmap = vec![0_u8; model.dimension.div_ceil(8)];
    let mut values = Vec::with_capacity(model.weights.len() * 4);
    let mut previous = None;
    for (index, weight) in &model.weights {
        if *index as usize >= model.dimension || !weight.is_finite() {
            return Err(invalid("model contains invalid index or weight"));
        }
        if previous.is_some_and(|value| value >= *index) {
            return Err(invalid("model weight indices must be strictly increasing"));
        }
        previous = Some(*index);
        bitmap[*index as usize / 8] |= 1 << (*index % 8);
        values.extend_from_slice(&weight.to_le_bytes());
    }
    let mut payload = Vec::with_capacity(12 + bitmap.len() + values.len());
    payload.extend_from_slice(&(model.dimension as u32).to_le_bytes());
    payload.extend_from_slice(&model.feature_schema.to_le_bytes());
    payload.extend_from_slice(&(model.weights.len() as u32).to_le_bytes());
    payload.extend_from_slice(&bitmap);
    payload.extend_from_slice(&values);
    let mut output = Vec::with_capacity(HEADER_LEN + payload.len());
    output.extend_from_slice(MAGIC);
    output.extend_from_slice(&COMPACT_VERSION.to_le_bytes());
    output.extend_from_slice(&crc32(&payload).to_le_bytes());
    output.extend_from_slice(&payload);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, output)
}

pub fn read(path: &Path) -> io::Result<Model> {
    let data = fs::read(path)?;
    if data.len() < HEADER_LEN + 12 || data.len() > MAX_MODEL_BYTES {
        return Err(invalid("model size is outside the supported range"));
    }
    if &data[..8] != MAGIC {
        return Err(invalid("invalid FTRL model magic"));
    }
    let version = u32::from_le_bytes(data[8..12].try_into().unwrap());
    if version != VERSION && version != COMPACT_VERSION {
        return Err(invalid(format!("unsupported FTRL model version {version}")));
    }
    let expected_crc = u32::from_le_bytes(data[12..16].try_into().unwrap());
    let payload = &data[HEADER_LEN..];
    if crc32(payload) != expected_crc {
        return Err(invalid("FTRL model checksum mismatch"));
    }
    let dimension = u32::from_le_bytes(payload[..4].try_into().unwrap()) as usize;
    let feature_schema = u32::from_le_bytes(payload[4..8].try_into().unwrap());
    let count = u32::from_le_bytes(payload[8..12].try_into().unwrap()) as usize;
    if dimension == 0
        || dimension > MAX_DIMENSION
        || !matches!(
            feature_schema,
            FEATURE_SCHEMA_V1 | FEATURE_SCHEMA_V2 | FEATURE_SCHEMA_V3
        )
    {
        return Err(invalid("unsupported FTRL dimension or feature schema"));
    }
    if version == COMPACT_VERSION {
        return read_compact(&payload[12..], dimension, feature_schema, count);
    }
    let expected_length = 12_usize
        .checked_add(
            count
                .checked_mul(8)
                .ok_or_else(|| invalid("model count overflow"))?,
        )
        .ok_or_else(|| invalid("model length overflow"))?;
    if expected_length != payload.len() {
        return Err(invalid("FTRL model payload length mismatch"));
    }
    let mut weights = Vec::with_capacity(count);
    let mut offset = 12;
    let mut previous = None;
    for _ in 0..count {
        let index = u32::from_le_bytes(payload[offset..offset + 4].try_into().unwrap());
        let weight = f32::from_le_bytes(payload[offset + 4..offset + 8].try_into().unwrap());
        offset += 8;
        if index as usize >= dimension
            || !weight.is_finite()
            || previous.is_some_and(|value| value >= index)
        {
            return Err(invalid("FTRL model contains invalid weights"));
        }
        previous = Some(index);
        weights.push((index, weight));
    }
    Ok(Model {
        dimension,
        feature_schema,
        weights,
    })
}

fn read_compact(
    body: &[u8],
    dimension: usize,
    feature_schema: u32,
    count: usize,
) -> io::Result<Model> {
    let bitmap_bytes = dimension.div_ceil(8);
    if count > dimension || body.len() != bitmap_bytes + count * 4 {
        return Err(invalid("FTRL model payload length mismatch"));
    }
    let (bitmap, values) = body.split_at(bitmap_bytes);
    let mut weights = Vec::with_capacity(count);
    for (byte_index, byte) in bitmap.iter().enumerate() {
        let mut bits = *byte;
        while bits != 0 {
            let index = byte_index * 8 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            if index >= dimension || weights.len() == count {
                return Err(invalid("FTRL model contains invalid weights"));
            }
            let at = weights.len() * 4;
            let weight = f32::from_le_bytes(values[at..at + 4].try_into().unwrap());
            if !weight.is_finite() {
                return Err(invalid("FTRL model contains invalid weights"));
            }
            weights.push((index as u32, weight));
        }
    }
    if weights.len() != count {
        return Err(invalid("FTRL model weight count mismatch"));
    }
    Ok(Model {
        dimension,
        feature_schema,
        weights,
    })
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = 0_u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
