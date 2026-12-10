use super::*;

#[derive(Clone, Debug, PartialEq)]
pub struct RerankPreviewPayload {
    pub candidates: Vec<DecodeCandidatePayload>,
    /// One-based position in the primary list; zero means not in that list.
    pub primary_ranks: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;
    fn candidate(id: u64, text: &str, rank: u8) -> DecodeCandidatePayload {
        DecodeCandidatePayload {
            stable_id: id,
            text: text.into(),
            score: 3.0,
            base_rank: rank,
            consumed_input_bytes: 5,
        }
    }
    #[test]
    fn rerank_preview_preserves_independent_order_and_validates_mapping() {
        let primary = vec![candidate(1, "你好", 0), candidate(2, "你号", 1)];
        let preview = RerankPreviewPayload {
            candidates: vec![candidate(2, "你号", 0), candidate(1, "你好", 1)],
            primary_ranks: vec![2, 1],
        };
        assert_eq!(
            RerankPreviewPayload::decode(&preview.encode().unwrap()).unwrap(),
            preview
        );
        let mut response = ContextRankResponsePayload::unavailable(1, 3, [1; 32]).result;
        response.status = DecodeStatus::Ready;
        response.resolution = DecodeResolutionKind::Exact;
        response.consumed_input_bytes = 5;
        response.candidates = primary.clone();
        response.rerank_preview = Some(preview);
        assert_eq!(
            DecodeResponsePayload::decode(&response.encode().unwrap()).unwrap(),
            response
        );
        let legacy =
            DecodeResponsePayload::decode_for_minor(&response.encode_for_minor(8).unwrap(), 8)
                .unwrap();
        assert_eq!(legacy.candidates, primary);
        assert!(legacy.rerank_preview.is_none());
        response.rerank_preview.as_mut().unwrap().primary_ranks[0] = 1;
        assert!(
            response.encode().is_err(),
            "comparison origin must identify the same primary candidate"
        );
    }
    #[test]
    fn malformed_rerank_preview_is_rejected() {
        let mut preview = RerankPreviewPayload {
            candidates: vec![candidate(1, "你好", 0)],
            primary_ranks: vec![1],
        };
        let mut bytes = preview.encode().unwrap();
        bytes.push(0);
        assert!(RerankPreviewPayload::decode(&bytes).is_err());
        preview.candidates[0].score = f32::NAN;
        assert!(preview.encode().is_err());
        preview.candidates[0].score = 1.0;
        preview.primary_ranks.clear();
        assert!(preview.encode().is_err());
    }
}

impl RerankPreviewPayload {
    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        self.validate()?;
        let mut bytes = vec![self.candidates.len() as u8];
        bytes.extend_from_slice(&self.primary_ranks);
        for candidate in &self.candidates {
            let start = bytes.len();
            bytes.resize(start + DECODE_CANDIDATE_FIXED_BYTES, 0);
            put_u64(&mut bytes, start, candidate.stable_id);
            put_u32(&mut bytes, start + 8, candidate.score.to_bits());
            bytes[start + 12] = candidate.base_rank;
            put_u16(&mut bytes, start + 14, candidate.consumed_input_bytes);
            put_u16(&mut bytes, start + 16, candidate.text.len() as u16);
            bytes.extend_from_slice(candidate.text.as_bytes());
        }
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        let Some((&count, _)) = bytes.split_first() else {
            return Err(ProtocolError::InvalidDecodeResponse(
                "rerank preview header",
            ));
        };
        if usize::from(count) > MAX_DECODE_CANDIDATES {
            return Err(ProtocolError::InvalidDecodeResponse("rerank preview count"));
        }
        let mut offset = 1;
        let primary_ranks =
            take_bytes(bytes, &mut offset, usize::from(count), "primary ranks")?.to_vec();
        let mut candidates = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            let fixed = take_bytes(
                bytes,
                &mut offset,
                DECODE_CANDIDATE_FIXED_BYTES,
                "rerank candidate",
            )?;
            if fixed[13] != 0 || get_u16(fixed, 18) != 0 {
                return Err(ProtocolError::InvalidDecodeResponse("rerank reserved bits"));
            }
            let text = take_utf8(
                bytes,
                &mut offset,
                usize::from(get_u16(fixed, 16)),
                "rerank text",
            )?
            .to_owned();
            candidates.push(DecodeCandidatePayload {
                stable_id: get_u64(fixed, 0),
                text,
                score: f32::from_bits(get_u32(fixed, 8)),
                base_rank: fixed[12],
                consumed_input_bytes: get_u16(fixed, 14),
            });
        }
        if offset != bytes.len() {
            return Err(ProtocolError::InvalidDecodeResponse(
                "rerank trailing bytes",
            ));
        }
        let value = Self {
            candidates,
            primary_ranks,
        };
        value.validate()?;
        Ok(value)
    }

    pub(super) fn validate(&self) -> Result<(), ProtocolError> {
        let mut ids = BTreeSet::new();
        if self.candidates.len() > MAX_DECODE_CANDIDATES
            || self.candidates.len() != self.primary_ranks.len()
            || self
                .primary_ranks
                .iter()
                .any(|rank| usize::from(*rank) > MAX_DECODE_CANDIDATES)
            || self
                .candidates
                .iter()
                .enumerate()
                .any(|(index, candidate)| {
                    candidate.stable_id == 0
                        || !ids.insert(candidate.stable_id)
                        || candidate.text.is_empty()
                        || candidate.text.len() > MAX_DECODE_CANDIDATE_UTF8_BYTES
                        || candidate.text.chars().count() > MAX_DECODE_CANDIDATE_CHARS
                        || !candidate.score.is_finite()
                        || usize::from(candidate.base_rank) != index
                        || candidate.consumed_input_bytes == 0
                        || usize::from(candidate.consumed_input_bytes) > MAX_DECODE_PINYIN_BYTES
                })
        {
            return Err(ProtocolError::InvalidDecodeResponse(
                "rerank preview candidate",
            ));
        }
        Ok(())
    }
}
