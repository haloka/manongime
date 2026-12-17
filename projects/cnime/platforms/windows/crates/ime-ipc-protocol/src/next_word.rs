use super::*;

pub const NEXT_WORD_SCHEMA_VERSION: u16 = 1;
pub const MAX_NEXT_WORD_DEADLINE_MS: u16 = 120;
pub const MAX_NEXT_WORD_CONTEXT_CHARS: usize = 64;
pub const MAX_NEXT_WORD_CONTEXT_UTF8_BYTES: usize = MAX_NEXT_WORD_CONTEXT_CHARS * 4;
pub const MAX_NEXT_WORD_PREV_CHARS: usize = 16;
pub const MAX_NEXT_WORD_PREV_UTF8_BYTES: usize = MAX_NEXT_WORD_PREV_CHARS * 4;
pub const MAX_NEXT_WORD_CANDIDATES: usize = 16;
pub const MAX_NEXT_WORD_CANDIDATE_CHARS: usize = 16;
pub const MAX_NEXT_WORD_CANDIDATE_UTF8_BYTES: usize = MAX_NEXT_WORD_CANDIDATE_CHARS * 4;

/// `NextWordRequestPayload.flags`: allows Host to record `(prev2, prev1)` in `ime-user-data`
/// when both words came from a contiguous, non-sensitive Chinese commit.
pub const NEXT_WORD_FLAG_RECORD_PAIR: u8 = 1 << 0;
/// `NextWordRequestPayload.flags`: comma/semicolon continuation query that hits classics/folk
/// clauses exclusively without falling back to modern LM or recording personal bigram pairs.
pub const NEXT_WORD_FLAG_CLASSICS_ONLY: u8 = 1 << 1;
pub const NEXT_WORD_KNOWN_REQUEST_FLAGS: u8 =
    NEXT_WORD_FLAG_RECORD_PAIR | NEXT_WORD_FLAG_CLASSICS_ONLY;

/// `NextWordResultEntryPayload.flags`: entry was boosted/recalled from personal bigram history.
pub const NEXT_WORD_RESULT_FLAG_PERSONAL: u8 = 1 << 0;
/// `NextWordResultEntryPayload.flags`: entry was scored by the neural language model.
pub const NEXT_WORD_RESULT_FLAG_NEURAL: u8 = 1 << 1;
/// `NextWordResultEntryPayload.flags`: entry is a classics/folk continuation (`续句 · Tab`).
pub const NEXT_WORD_RESULT_FLAG_CLASSICS: u8 = 1 << 2;
/// `NextWordResultEntryPayload.flags`: entry carries a trailing `(u8 len, utf8)` attribution subtitle.
pub const NEXT_WORD_RESULT_FLAG_HAS_SUBTITLE: u8 = 1 << 3;
pub const NEXT_WORD_KNOWN_RESULT_FLAGS: u8 = NEXT_WORD_RESULT_FLAG_PERSONAL
    | NEXT_WORD_RESULT_FLAG_NEURAL
    | NEXT_WORD_RESULT_FLAG_CLASSICS
    | NEXT_WORD_RESULT_FLAG_HAS_SUBTITLE;
pub const NEXT_WORD_LEGACY_RESULT_FLAGS: u8 =
    NEXT_WORD_RESULT_FLAG_PERSONAL | NEXT_WORD_RESULT_FLAG_NEURAL;

#[derive(Clone, Debug, PartialEq)]
pub struct NextWordCandidatePayload {
    pub stable_id: u64,
    pub text: String,
    pub base_score: f32,
    pub base_rank: u8,
}

/// Dual-mode next-word request carried in `MessageKind::NextWordRequest = 12`:
/// - Full recall + neural rerank mode (Windows local TIP): `candidates` is empty and
///   `max_candidates > 0` (`1..=16`).
/// - Pure neural rerank mode (Android P2P QUIC datagram): `candidates` is non-empty (`1..=16`)
///   and `max_candidates == 0`.
#[derive(Clone, Debug, PartialEq)]
pub struct NextWordRequestPayload {
    pub context_epoch: u64,
    pub pool_revision: u64,
    pub deadline_ms: u16,
    pub max_candidates: u8,
    pub flags: u8,
    pub prev2: String,
    pub prev1: String,
    pub left_context: String,
    pub candidates: Vec<NextWordCandidatePayload>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NextWordResultEntryPayload {
    pub stable_id: u64,
    /// Populated in full-recall mode; empty in pure-rerank mode to keep QUIC datagrams compact.
    pub text: String,
    pub score: f32,
    pub flags: u8,
    pub subtitle: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NextWordResponsePayload {
    pub context_epoch: u64,
    pub pool_revision: u64,
    pub inference_us: u64,
    pub entries: Vec<NextWordResultEntryPayload>,
}

fn validate_bounded_text(
    text: &str,
    max_chars: usize,
    max_bytes: usize,
    allow_empty: bool,
    err: &'static str,
) -> Result<(), ProtocolError> {
    if (!allow_empty && text.is_empty())
        || text.len() > max_bytes
        || text.chars().count() > max_chars
    {
        return Err(ProtocolError::InvalidDecodeRequest(err));
    }
    Ok(())
}

impl NextWordRequestPayload {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.context_epoch == 0
            || self.pool_revision == 0
            || self.deadline_ms == 0
            || self.deadline_ms > MAX_NEXT_WORD_DEADLINE_MS
            || self.flags & !NEXT_WORD_KNOWN_REQUEST_FLAGS != 0
            || self.candidates.len() > MAX_NEXT_WORD_CANDIDATES
            || usize::from(self.max_candidates) > MAX_NEXT_WORD_CANDIDATES
        {
            return Err(ProtocolError::InvalidDecodeRequest("next-word request header"));
        }
        let recall_mode = self.candidates.is_empty() && self.max_candidates > 0;
        let rerank_mode = !self.candidates.is_empty() && self.max_candidates == 0;
        if !recall_mode && !rerank_mode {
            return Err(ProtocolError::InvalidDecodeRequest("next-word request mode"));
        }
        validate_bounded_text(
            &self.prev2,
            MAX_NEXT_WORD_PREV_CHARS,
            MAX_NEXT_WORD_PREV_UTF8_BYTES,
            true,
            "next-word prev2",
        )?;
        validate_bounded_text(
            &self.prev1,
            MAX_NEXT_WORD_PREV_CHARS,
            MAX_NEXT_WORD_PREV_UTF8_BYTES,
            true,
            "next-word prev1",
        )?;
        validate_bounded_text(
            &self.left_context,
            MAX_NEXT_WORD_CONTEXT_CHARS,
            MAX_NEXT_WORD_CONTEXT_UTF8_BYTES,
            true,
            "next-word left_context",
        )?;
        if recall_mode && self.prev1.is_empty() && self.left_context.is_empty() {
            return Err(ProtocolError::InvalidDecodeRequest("next-word empty context"));
        }
        let mut seen = BTreeSet::new();
        for cand in &self.candidates {
            if cand.stable_id == 0
                || !cand.base_score.is_finite()
                || !seen.insert(cand.stable_id)
            {
                return Err(ProtocolError::InvalidDecodeRequest("next-word candidate"));
            }
            validate_bounded_text(
                &cand.text,
                MAX_NEXT_WORD_CANDIDATE_CHARS,
                MAX_NEXT_WORD_CANDIDATE_UTF8_BYTES,
                false,
                "next-word candidate text",
            )?;
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        self.validate()?;
        let mut out = Vec::with_capacity(
            32 + self.prev2.len() + self.prev1.len() + self.left_context.len() + self.candidates.len() * 24,
        );
        out.extend_from_slice(&NEXT_WORD_SCHEMA_VERSION.to_le_bytes());
        out.extend_from_slice(&self.deadline_ms.to_le_bytes());
        out.push(self.max_candidates);
        out.push(self.flags);
        out.push(self.candidates.len() as u8);
        out.push(0); // reserved
        out.extend_from_slice(&self.context_epoch.to_le_bytes());
        out.extend_from_slice(&self.pool_revision.to_le_bytes());

        let write_str = |buf: &mut Vec<u8>, s: &str| {
            buf.extend_from_slice(&(s.len() as u16).to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
        };
        write_str(&mut out, &self.prev2);
        write_str(&mut out, &self.prev1);
        write_str(&mut out, &self.left_context);

        for cand in &self.candidates {
            out.extend_from_slice(&cand.stable_id.to_le_bytes());
            out.extend_from_slice(&cand.base_score.to_le_bytes());
            out.push(cand.base_rank);
            out.push(cand.text.len() as u8);
            out.extend_from_slice(cand.text.as_bytes());
        }
        validate_payload_len(out.len())?;
        Ok(out)
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        if input.len() < 24 {
            return Err(ProtocolError::InvalidDecodeRequest("next-word request truncated"));
        }
        let schema = get_u16(input, 0);
        if schema != NEXT_WORD_SCHEMA_VERSION || input[7] != 0 {
            return Err(ProtocolError::InvalidDecodeRequest("next-word request schema"));
        }
        let deadline_ms = get_u16(input, 2);
        let max_candidates = input[4];
        let flags = input[5];
        let cand_count = usize::from(input[6]);
        if cand_count > MAX_NEXT_WORD_CANDIDATES {
            return Err(ProtocolError::InvalidDecodeRequest("next-word candidate count"));
        }
        let context_epoch = get_u64(input, 8);
        let pool_revision = get_u64(input, 16);

        let mut cursor = 24_usize;
        let read_str = |pos: &mut usize| -> Result<String, ProtocolError> {
            if *pos + 2 > input.len() {
                return Err(ProtocolError::InvalidDecodeRequest("next-word string len"));
            }
            let len = usize::from(get_u16(input, *pos));
            *pos += 2;
            if *pos + len > input.len() {
                return Err(ProtocolError::InvalidDecodeRequest("next-word string eof"));
            }
            let s = std::str::from_utf8(&input[*pos..*pos + len])
                .map_err(|_| ProtocolError::InvalidDecodeRequest("next-word utf8"))?
                .to_owned();
            *pos += len;
            Ok(s)
        };
        let prev2 = read_str(&mut cursor)?;
        let prev1 = read_str(&mut cursor)?;
        let left_context = read_str(&mut cursor)?;

        let mut candidates = Vec::with_capacity(cand_count);
        for _ in 0..cand_count {
            if cursor + 14 > input.len() {
                return Err(ProtocolError::InvalidDecodeRequest("next-word candidate truncated"));
            }
            let stable_id = get_u64(input, cursor);
            let base_score = f32::from_le_bytes(input[cursor + 8..cursor + 12].try_into().unwrap());
            let base_rank = input[cursor + 12];
            let text_len = usize::from(input[cursor + 13]);
            cursor += 14;
            if cursor + text_len > input.len() {
                return Err(ProtocolError::InvalidDecodeRequest("next-word candidate text eof"));
            }
            let text = std::str::from_utf8(&input[cursor..cursor + text_len])
                .map_err(|_| ProtocolError::InvalidDecodeRequest("next-word candidate utf8"))?
                .to_owned();
            cursor += text_len;
            candidates.push(NextWordCandidatePayload {
                stable_id,
                text,
                base_score,
                base_rank,
            });
        }
        if cursor != input.len() {
            return Err(ProtocolError::InvalidDecodeRequest("next-word trailing bytes"));
        }
        let req = Self {
            context_epoch,
            pool_revision,
            deadline_ms,
            max_candidates,
            flags,
            prev2,
            prev1,
            left_context,
            candidates,
        };
        req.validate()?;
        Ok(req)
    }
}

impl NextWordResponsePayload {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        self.validate_for_minor(PROTOCOL_MINOR)
    }

    pub fn validate_for_minor(&self, protocol_minor: u16) -> Result<(), ProtocolError> {
        if self.context_epoch == 0
            || self.pool_revision == 0
            || self.entries.len() > MAX_NEXT_WORD_CANDIDATES
        {
            return Err(ProtocolError::InvalidDecodeResponse("next-word response header"));
        }
        let allowed_flags = if protocol_minor >= CANDIDATE_SUBTITLE_PROTOCOL_MINOR {
            NEXT_WORD_KNOWN_RESULT_FLAGS
        } else {
            NEXT_WORD_LEGACY_RESULT_FLAGS
        };
        let mut seen = BTreeSet::new();
        for entry in &self.entries {
            if entry.stable_id == 0
                || !entry.score.is_finite()
                || entry.flags & !allowed_flags != 0
                || !seen.insert(entry.stable_id)
                || entry.text.len() > MAX_NEXT_WORD_CANDIDATE_UTF8_BYTES
                || entry.text.chars().count() > MAX_NEXT_WORD_CANDIDATE_CHARS
            {
                return Err(ProtocolError::InvalidDecodeResponse("next-word response entry"));
            }
            if protocol_minor >= CANDIDATE_SUBTITLE_PROTOCOL_MINOR {
                let has_sub_flag = entry.flags & NEXT_WORD_RESULT_FLAG_HAS_SUBTITLE != 0;
                match &entry.subtitle {
                    Some(sub) => {
                        if !has_sub_flag
                            || sub.is_empty()
                            || sub.len() > MAX_CANDIDATE_SUBTITLE_UTF8_BYTES
                            || sub.chars().any(char::is_control)
                        {
                            return Err(ProtocolError::InvalidDecodeResponse(
                                "next-word response subtitle",
                            ));
                        }
                    }
                    None if has_sub_flag => {
                        return Err(ProtocolError::InvalidDecodeResponse(
                            "next-word response subtitle flag",
                        ));
                    }
                    None => {}
                }
            }
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        self.encode_for_minor(PROTOCOL_MINOR)
    }

    pub fn encode_for_minor(&self, protocol_minor: u16) -> Result<Vec<u8>, ProtocolError> {
        validate_protocol_minor(protocol_minor)?;
        let supports_subtitle = protocol_minor >= CANDIDATE_SUBTITLE_PROTOCOL_MINOR;
        if supports_subtitle {
            self.validate_for_minor(protocol_minor)?;
        } else {
            // Strip v13 flags/subtitles when downgrading cleanly to minor < 13.
            let mut downgraded = self.clone();
            for entry in &mut downgraded.entries {
                entry.flags &= NEXT_WORD_LEGACY_RESULT_FLAGS;
                entry.subtitle = None;
            }
            downgraded.validate_for_minor(protocol_minor)?;
        }
        let mut out = Vec::with_capacity(28 + self.entries.len() * 24);
        out.extend_from_slice(&NEXT_WORD_SCHEMA_VERSION.to_le_bytes());
        out.push(self.entries.len() as u8);
        out.push(0); // reserved
        out.extend_from_slice(&self.context_epoch.to_le_bytes());
        out.extend_from_slice(&self.pool_revision.to_le_bytes());
        out.extend_from_slice(&self.inference_us.to_le_bytes());
        for entry in &self.entries {
            out.extend_from_slice(&entry.stable_id.to_le_bytes());
            out.extend_from_slice(&entry.score.to_le_bytes());
            let mut flags = if supports_subtitle {
                entry.flags
            } else {
                entry.flags & NEXT_WORD_LEGACY_RESULT_FLAGS
            };
            let subtitle_bytes = if supports_subtitle {
                entry.subtitle.as_deref().filter(|s| !s.is_empty())
            } else {
                None
            };
            if subtitle_bytes.is_some() {
                flags |= NEXT_WORD_RESULT_FLAG_HAS_SUBTITLE;
            } else {
                flags &= !NEXT_WORD_RESULT_FLAG_HAS_SUBTITLE;
            }
            out.push(flags);
            out.push(entry.text.len() as u8);
            out.extend_from_slice(entry.text.as_bytes());
            if let Some(sub) = subtitle_bytes {
                out.push(sub.len() as u8);
                out.extend_from_slice(sub.as_bytes());
            }
        }
        validate_payload_len(out.len())?;
        Ok(out)
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        Self::decode_for_minor(input, PROTOCOL_MINOR)
    }

    pub fn decode_for_minor(input: &[u8], protocol_minor: u16) -> Result<Self, ProtocolError> {
        validate_protocol_minor(protocol_minor)?;
        if input.len() < 28 {
            return Err(ProtocolError::InvalidDecodeResponse("next-word response truncated"));
        }
        let schema = get_u16(input, 0);
        if schema != NEXT_WORD_SCHEMA_VERSION || input[3] != 0 {
            return Err(ProtocolError::InvalidDecodeResponse("next-word response schema"));
        }
        let count = usize::from(input[2]);
        if count > MAX_NEXT_WORD_CANDIDATES {
            return Err(ProtocolError::InvalidDecodeResponse("next-word response count"));
        }
        let context_epoch = get_u64(input, 4);
        let pool_revision = get_u64(input, 12);
        let inference_us = get_u64(input, 20);
        let supports_subtitle = protocol_minor >= CANDIDATE_SUBTITLE_PROTOCOL_MINOR;
        let mut cursor = 28_usize;
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            if cursor + 14 > input.len() {
                return Err(ProtocolError::InvalidDecodeResponse("next-word entry truncated"));
            }
            let stable_id = get_u64(input, cursor);
            let score = f32::from_le_bytes(input[cursor + 8..cursor + 12].try_into().unwrap());
            let flags = input[cursor + 12];
            let text_len = usize::from(input[cursor + 13]);
            cursor += 14;
            if cursor + text_len > input.len() {
                return Err(ProtocolError::InvalidDecodeResponse("next-word entry text eof"));
            }
            let text = std::str::from_utf8(&input[cursor..cursor + text_len])
                .map_err(|_| ProtocolError::InvalidDecodeResponse("next-word entry utf8"))?
                .to_owned();
            cursor += text_len;
            let subtitle = if supports_subtitle && flags & NEXT_WORD_RESULT_FLAG_HAS_SUBTITLE != 0 {
                if cursor + 1 > input.len() {
                    return Err(ProtocolError::InvalidDecodeResponse("next-word entry subtitle len"));
                }
                let sub_len = usize::from(input[cursor]);
                cursor += 1;
                if sub_len == 0 || cursor + sub_len > input.len() {
                    return Err(ProtocolError::InvalidDecodeResponse("next-word entry subtitle eof"));
                }
                let sub = std::str::from_utf8(&input[cursor..cursor + sub_len])
                    .map_err(|_| ProtocolError::InvalidDecodeResponse("next-word subtitle utf8"))?
                    .to_owned();
                cursor += sub_len;
                Some(sub)
            } else {
                None
            };
            entries.push(NextWordResultEntryPayload {
                stable_id,
                text,
                score,
                flags,
                subtitle,
            });
        }
        if cursor != input.len() {
            return Err(ProtocolError::InvalidDecodeResponse("next-word response trailing"));
        }
        let resp = Self {
            context_epoch,
            pool_revision,
            inference_us,
            entries,
        };
        resp.validate_for_minor(protocol_minor)?;
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_word_dual_mode_request_and_response_roundtrip() {
        let recall_req = NextWordRequestPayload {
            context_epoch: 3,
            pool_revision: 9,
            deadline_ms: 45,
            max_candidates: 15,
            flags: NEXT_WORD_FLAG_RECORD_PAIR,
            prev2: "码农".to_owned(),
            prev1: "输入法".to_owned(),
            left_context: "我喜欢码农输入法".to_owned(),
            candidates: Vec::new(),
        };
        let encoded = recall_req.encode().expect("encode recall");
        assert_eq!(NextWordRequestPayload::decode(&encoded).unwrap(), recall_req);

        let rerank_req = NextWordRequestPayload {
            context_epoch: 4,
            pool_revision: 12,
            deadline_ms: 120,
            max_candidates: 0,
            flags: 0,
            prev2: String::new(),
            prev1: "今天".to_owned(),
            left_context: "今天".to_owned(),
            candidates: vec![
                NextWordCandidatePayload {
                    stable_id: 1,
                    text: "天气".to_owned(),
                    base_score: -1.2,
                    base_rank: 0,
                },
                NextWordCandidatePayload {
                    stable_id: 2,
                    text: "晚上".to_owned(),
                    base_score: -1.8,
                    base_rank: 1,
                },
            ],
        };
        let encoded_rerank = rerank_req.encode().expect("encode rerank");
        assert!(encoded_rerank.len() < 200);
        assert_eq!(
            NextWordRequestPayload::decode(&encoded_rerank).unwrap(),
            rerank_req
        );

        let resp = NextWordResponsePayload {
            context_epoch: 3,
            pool_revision: 9,
            inference_us: 2450,
            entries: vec![
                NextWordResultEntryPayload {
                    stable_id: 1,
                    text: "开发".to_owned(),
                    score: -0.95,
                    flags: NEXT_WORD_RESULT_FLAG_PERSONAL | NEXT_WORD_RESULT_FLAG_NEURAL,
                    subtitle: None,
                },
                NextWordResultEntryPayload {
                    stable_id: 2,
                    text: String::new(),
                    score: -1.45,
                    flags: NEXT_WORD_RESULT_FLAG_NEURAL,
                    subtitle: None,
                },
            ],
        };
        let resp_bytes = resp.encode().expect("encode resp");
        assert_eq!(NextWordResponsePayload::decode(&resp_bytes).unwrap(), resp);
        assert_eq!(resp.encode_for_minor(12).unwrap(), resp_bytes);
        assert_eq!(resp.encode_for_minor(11).unwrap(), resp_bytes);

        let classics_resp = NextWordResponsePayload {
            context_epoch: 3,
            pool_revision: 9,
            inference_us: 180,
            entries: vec![NextWordResultEntryPayload {
                stable_id: 42,
                text: "上山打老虎".to_owned(),
                score: 12.0,
                flags: NEXT_WORD_RESULT_FLAG_CLASSICS | NEXT_WORD_RESULT_FLAG_HAS_SUBTITLE,
                subtitle: Some("传统童谣".to_owned()),
            }],
        };
        let v13_bytes = classics_resp.encode_for_minor(13).expect("v13");
        assert_eq!(
            NextWordResponsePayload::decode_for_minor(&v13_bytes, 13).unwrap(),
            classics_resp
        );
        let v12_bytes = classics_resp.encode_for_minor(12).expect("v12 downgrade");
        let v12_decoded = NextWordResponsePayload::decode_for_minor(&v12_bytes, 12).unwrap();
        assert_eq!(v12_decoded.entries[0].flags, 0);
        assert_eq!(v12_decoded.entries[0].subtitle, None);
        assert_eq!(v12_decoded.entries[0].text, "上山打老虎");
    }

    #[test]
    fn next_word_rejects_ambiguous_mode_and_invalid_values() {
        let mut bad = NextWordRequestPayload {
            context_epoch: 1,
            pool_revision: 1,
            deadline_ms: 45,
            max_candidates: 5,
            flags: 0,
            prev2: String::new(),
            prev1: "你好".to_owned(),
            left_context: "你好".to_owned(),
            candidates: vec![NextWordCandidatePayload {
                stable_id: 1,
                text: "世界".to_owned(),
                base_score: -1.0,
                base_rank: 0,
            }],
        };
        assert!(bad.encode().is_err(), "cannot mix recall and rerank modes");
        bad.max_candidates = 0;
        bad.candidates[0].base_score = f32::NAN;
        assert!(bad.encode().is_err(), "NaN score must fail");
    }
}
