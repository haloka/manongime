use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContextRankRequestPayload {
    pub ticket: u64,
    pub context_epoch: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    fn result() -> DecodeResponsePayload {
        DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 17,
            status: DecodeStatus::Ready,
            resolution: DecodeResolutionKind::Decoded,
            correction: DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: 3,
            elapsed_us: 1000,
            engine_generation_id: [1; 32],
            lexicon_schema: LEXICON_SCHEMA_VERSION,
            decoder_schema: DECODER_SCHEMA_VERSION,
            consumed_input_bytes: 5,
            candidates: vec![DecodeCandidatePayload {
                stable_id: 5,
                text: "你好".into(),
                score: 0.7,
                base_rank: 0,
                consumed_input_bytes: 5,
            }],
            candidate_subtitles: Vec::new(),
        }
    }
    #[test]
    fn context_rank_roundtrips_and_legacy_decode_omits_ticket() {
        let request = ContextRankRequestPayload {
            ticket: 17,
            context_epoch: 3,
        };
        assert_eq!(
            ContextRankRequestPayload::decode(&request.encode().unwrap()).unwrap(),
            request
        );
        let preview = ContextRankResponsePayload {
            status: ContextRankStatus::Ready,
            original_ranks: vec![3],
            result: result(),
        };
        assert_eq!(
            ContextRankResponsePayload::decode(&preview.encode().unwrap()).unwrap(),
            preview
        );
        let old =
            DecodeResponsePayload::decode_for_minor(&result().encode_for_minor(7).unwrap(), 7)
                .unwrap();
        assert_eq!(old.context_rank_ticket, 0);
        assert_eq!(old.candidates, result().candidates);
        assert_eq!(
            DecodeResponsePayload::decode(&result().encode().unwrap()).unwrap(),
            result()
        );
    }
    #[test]
    fn context_rank_rejects_malformed_identity_scores_and_state() {
        assert!(
            ContextRankRequestPayload {
                ticket: 0,
                context_epoch: 3
            }
            .encode()
            .is_err()
        );
        assert!(ContextRankRequestPayload::decode(&[0; 15]).is_err());
        let mut preview = ContextRankResponsePayload {
            status: ContextRankStatus::Pending,
            original_ranks: vec![3],
            result: result(),
        };
        assert!(preview.encode().is_err());
        preview.status = ContextRankStatus::Ready;
        preview.result.candidates[0].score = f32::NAN;
        assert!(preview.encode().is_err());
        let mut encoded = ContextRankResponsePayload {
            status: ContextRankStatus::Ready,
            original_ranks: vec![3],
            result: result(),
        }
        .encode()
        .unwrap();
        encoded.push(0);
        assert!(ContextRankResponsePayload::decode(&encoded).is_err());
    }
}

impl ContextRankRequestPayload {
    pub fn encode(self) -> Result<Vec<u8>, ProtocolError> {
        if self.ticket == 0 || self.context_epoch == 0 {
            return Err(ProtocolError::InvalidDecodeRequest("context rank identity"));
        }
        let mut bytes = self.ticket.to_le_bytes().to_vec();
        bytes.extend_from_slice(&self.context_epoch.to_le_bytes());
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() != 16 {
            return Err(ProtocolError::InvalidDecodeRequest(
                "context rank request size",
            ));
        }
        let result = Self {
            ticket: get_u64(bytes, 0),
            context_epoch: get_u64(bytes, 8),
        };
        result.encode()?;
        Ok(result)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ContextRankStatus {
    Pending = 0,
    Ready = 1,
    Unavailable = 2,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextRankResponsePayload {
    pub status: ContextRankStatus,
    pub original_ranks: Vec<u8>,
    pub result: DecodeResponsePayload,
}

impl ContextRankResponsePayload {
    pub fn unavailable(ticket: u64, context_epoch: u64, engine_generation_id: [u8; 32]) -> Self {
        Self {
            status: ContextRankStatus::Unavailable,
            original_ranks: Vec::new(),
            result: DecodeResponsePayload {
                rerank_preview: None,
                context_rank_ticket: ticket,
                status: DecodeStatus::NoCandidates,
                resolution: DecodeResolutionKind::None,
                correction: DecodeCorrectionKind::None,
                correction_start: 0,
                correction_end: 0,
                corrected_syllable: String::new(),
                context_epoch,
                elapsed_us: 0,
                engine_generation_id,
                lexicon_schema: LEXICON_SCHEMA_VERSION,
                decoder_schema: DECODER_SCHEMA_VERSION,
                consumed_input_bytes: 0,
                candidates: Vec::new(),
                candidate_subtitles: Vec::new(),
            },
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        self.validate()?;
        let mut bytes = vec![self.status as u8, self.original_ranks.len() as u8];
        bytes.extend_from_slice(&self.original_ranks);
        bytes.extend(self.result.encode_for_minor(CONTEXT_RANK_PROTOCOL_MINOR)?);
        validate_payload_len(bytes.len())?;
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        let Some((status, body)) = bytes.split_first() else {
            return Err(ProtocolError::InvalidDecodeResponse(
                "context rank response size",
            ));
        };
        let status = match status {
            0 => ContextRankStatus::Pending,
            1 => ContextRankStatus::Ready,
            2 => ContextRankStatus::Unavailable,
            _ => return Err(ProtocolError::InvalidDecodeResponse("context rank status")),
        };
        let Some((count, body)) = body.split_first() else {
            return Err(ProtocolError::InvalidDecodeResponse("context rank origins"));
        };
        if *count > 5 || body.len() < usize::from(*count) {
            return Err(ProtocolError::InvalidDecodeResponse("context rank origins"));
        }
        let (origins, body) = body.split_at(usize::from(*count));
        let result = Self {
            status,
            original_ranks: origins.to_vec(),
            result: DecodeResponsePayload::decode_for_minor(body, CONTEXT_RANK_PROTOCOL_MINOR)?,
        };
        result.validate()?;
        Ok(result)
    }

    fn validate(&self) -> Result<(), ProtocolError> {
        if self.result.context_rank_ticket == 0
            || self.original_ranks.len() != self.result.candidates.len()
            || self
                .original_ranks
                .iter()
                .any(|rank| !(1..=64).contains(rank))
            || self.result.candidates.len() > 5
            || (self.status == ContextRankStatus::Ready)
                != (self.result.status == DecodeStatus::Ready)
            || (self.status != ContextRankStatus::Ready && !self.result.candidates.is_empty())
        {
            return Err(ProtocolError::InvalidDecodeResponse("context rank preview"));
        }
        Ok(())
    }
}
