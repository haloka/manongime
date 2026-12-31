#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::error::Error;
use std::fmt::{self, Display, Formatter};
mod candidate_ui;
mod context_rank;
mod next_word;
mod rerank_preview;
pub use candidate_ui::{
    CANDIDATE_UI_FLAG_HAS_NEXT_PAGE, CANDIDATE_UI_FLAG_HAS_PREV_PAGE,
    CANDIDATE_UI_FLAG_HAS_SUBTITLES, CANDIDATE_UI_FLAG_HIGHLIGHT_SELECTION,
    CANDIDATE_UI_FLAG_PREDICTION_MODE, CANDIDATE_UI_FLAG_SELECTED_PRESENT,
    CANDIDATE_UI_KNOWN_FLAGS, CandidateUiAckPayload, CandidateUiActionKind,
    CandidateUiActionPayload, CandidateUiActionWaitPayload, CandidateUiPhase,
    CandidateUiRowPayload, CandidateUiUpdatePayload, CandidateUiWaitingHint,
    MAX_CANDIDATE_UI_ACTION_WAIT_MS, MAX_CANDIDATE_UI_ANNOTATION_UTF8_BYTES,
    MAX_CANDIDATE_UI_PREEDIT_UTF8_BYTES,
};
pub use context_rank::{ContextRankRequestPayload, ContextRankResponsePayload, ContextRankStatus};
pub use next_word::{
    MAX_NEXT_WORD_CANDIDATE_CHARS, MAX_NEXT_WORD_CANDIDATE_UTF8_BYTES, MAX_NEXT_WORD_CANDIDATES,
    MAX_NEXT_WORD_CONTEXT_CHARS, MAX_NEXT_WORD_CONTEXT_UTF8_BYTES, MAX_NEXT_WORD_DEADLINE_MS,
    MAX_NEXT_WORD_PREV_CHARS, MAX_NEXT_WORD_PREV_UTF8_BYTES, NEXT_WORD_FLAG_CLASSICS_ONLY,
    NEXT_WORD_FLAG_RECORD_PAIR, NEXT_WORD_KNOWN_REQUEST_FLAGS, NEXT_WORD_KNOWN_RESULT_FLAGS,
    NEXT_WORD_RESULT_FLAG_CLASSICS, NEXT_WORD_RESULT_FLAG_HAS_SUBTITLE,
    NEXT_WORD_RESULT_FLAG_NEURAL, NEXT_WORD_RESULT_FLAG_PERSONAL, NEXT_WORD_SCHEMA_VERSION,
    NextWordCandidatePayload, NextWordRequestPayload, NextWordResponsePayload,
    NextWordResultEntryPayload,
};
pub use rerank_preview::RerankPreviewPayload;

pub const MAGIC: [u8; 4] = *b"CNIP";
pub const HEADER_BYTES: usize = 48;
pub const MAX_FRAME_BYTES: usize = 65_536;
pub const MAX_PAYLOAD_BYTES: usize = MAX_FRAME_BYTES - HEADER_BYTES;
pub const MAX_BUFFERED_BYTES: usize = MAX_FRAME_BYTES * 2;
pub const MAX_CONTEXT_UTF8_BYTES: usize = 4_096;
pub const MAX_CANDIDATES: usize = 64;
pub const MAX_CANDIDATE_UTF8_BYTES: usize = 256;
pub const PROTOCOL_MAJOR: u16 = 1;
pub const PROTOCOL_MINOR: u16 = 13;
/// P2P QUIC datagram `CNIP` wire version (strictly `(2, 0)` LE; isolated from Windows local Named Pipe `(1, 13)`).
pub const P2P_QUIC_PROTOCOL_MAJOR: u16 = 2;
pub const P2P_QUIC_PROTOCOL_MINOR: u16 = 0;
pub const CANCEL_PAYLOAD_BYTES: usize = 4;
pub const CANCEL_REASON_SUPERSEDED: u16 = 1;
pub const CANDIDATE_SUBTITLE_PROTOCOL_MINOR: u16 = 13;
pub const HOSTED_CANDIDATE_UI_PROTOCOL_MINOR: u16 = 12;
pub const NEXT_WORD_PROTOCOL_MINOR: u16 = 11;
pub const OUTPUT_SCRIPT_PROTOCOL_MINOR: u16 = 10;
pub const RERANK_PREVIEW_PROTOCOL_MINOR: u16 = 9;
pub const CONTEXT_RANK_PROTOCOL_MINOR: u16 = 8;
pub const CAPABILITY_CONTEXT_RANK: u64 = 1 << 9;
pub const MIN_COMPATIBLE_PROTOCOL_MINOR: u16 = 0;
pub const PARTIAL_DECODE_CANDIDATES_PROTOCOL_MINOR: u16 = 2;
pub const CANDIDATE_FEEDBACK_PROTOCOL_MINOR: u16 = 3;
pub const INPUT_CONFIG_PROTOCOL_MINOR: u16 = 4;
pub const FRONTEND_STATUS_PROTOCOL_MINOR: u16 = 5;
pub const CONTEXT_SESSION_PROTOCOL_MINOR: u16 = 6;
pub const SENSITIVE_BASE_DECODE_PROTOCOL_MINOR: u16 = 7;
pub const CAPABILITY_HEALTH: u64 = 1 << 0;
pub const CAPABILITY_RANK: u64 = 1 << 1;
pub const CAPABILITY_SHUTDOWN: u64 = 1 << 2;
pub const CAPABILITY_DECODE: u64 = 1 << 3;
pub const CAPABILITY_PARTIAL_DECODE_CANDIDATES: u64 = 1 << 4;
pub const CAPABILITY_CANDIDATE_FEEDBACK: u64 = 1 << 5;
pub const CAPABILITY_INPUT_CONFIG: u64 = 1 << 6;
pub const CAPABILITY_FRONTEND_STATUS: u64 = 1 << 7;
pub const CAPABILITY_CONTEXT_SESSION: u64 = 1 << 8;
/// Control-pipe only: the status update may carry cumulative typing counters (docs/120).
pub const CAPABILITY_TYPING_STATS: u64 = 1 << 10;
/// Decode pipe only: the decode request may carry the document text right of the caret
/// (docs/139). A peer that did not acknowledge it must be sent the field empty.
pub const CAPABILITY_DOCUMENT_RIGHT_CONTEXT: u64 = 1 << 11;
/// Decode pipe only: supports `MessageKind::NextWordRequest = 12` / `NextWordResponse = 13`.
pub const CAPABILITY_NEXT_WORD: u64 = 1 << 12;
/// Data & CandidateUi pipes: Host renders and hosts the candidate popup out-of-process.
pub const CAPABILITY_HOSTED_CANDIDATE_UI: u64 = 1 << 13;
/// Data, NextWord & CandidateUi pipes: carries classics/literature attribution subtitles.
pub const CAPABILITY_CANDIDATE_SUBTITLE: u64 = 1 << 14;
pub const MAX_CANDIDATE_SUBTITLE_UTF8_BYTES: usize = 64;
pub const INPUT_CONFIG_SCHEMA_VERSION: u16 = 1;
pub const INPUT_CONFIG_FLAG_CHINESE_MODE: u16 = 1 << 0;
pub const INPUT_CONFIG_FLAG_FULL_WIDTH_PUNCTUATION: u16 = 1 << 1;
pub const INPUT_CONFIG_FLAG_SHIFT_TOGGLE: u16 = 1 << 2;
pub const INPUT_CONFIG_FLAG_TRADITIONAL: u16 = 1 << 3;
pub const INPUT_CONFIG_KNOWN_FLAGS: u16 = INPUT_CONFIG_FLAG_CHINESE_MODE
    | INPUT_CONFIG_FLAG_FULL_WIDTH_PUNCTUATION
    | INPUT_CONFIG_FLAG_SHIFT_TOGGLE
    | INPUT_CONFIG_FLAG_TRADITIONAL;
pub const FRONTEND_STATUS_SCHEMA_VERSION: u16 = 1;
pub const FRONTEND_STATUS_TYPING_SCHEMA_VERSION: u16 = 2;
pub const FRONTEND_STATUS_FLAG_ACTIVE: u16 = 1 << 0;
pub const FRONTEND_STATUS_FLAG_FOCUSED: u16 = 1 << 1;
pub const FRONTEND_STATUS_FLAG_CHINESE_MODE: u16 = 1 << 2;
pub const FRONTEND_STATUS_FLAG_FULL_WIDTH_PUNCTUATION: u16 = 1 << 3;
pub const FRONTEND_STATUS_FLAG_SHIFT_TOGGLE: u16 = 1 << 4;
pub const FRONTEND_STATUS_FLAG_TRADITIONAL: u16 = 1 << 5;
pub const FRONTEND_STATUS_FLAG_SCRIPT_SWITCH: u16 = 1 << 6;
pub const FRONTEND_STATUS_KNOWN_FLAGS: u16 = FRONTEND_STATUS_FLAG_ACTIVE
    | FRONTEND_STATUS_FLAG_FOCUSED
    | FRONTEND_STATUS_FLAG_CHINESE_MODE
    | FRONTEND_STATUS_FLAG_FULL_WIDTH_PUNCTUATION
    | FRONTEND_STATUS_FLAG_SHIFT_TOGGLE
    | FRONTEND_STATUS_FLAG_TRADITIONAL
    | FRONTEND_STATUS_FLAG_SCRIPT_SWITCH;
pub const CONTEXT_SNAPSHOT_SCHEMA_VERSION: u16 = 1;
pub const MAX_CONTEXT_SNAPSHOT_CHARS: usize = 512;
pub const MAX_CONTEXT_SNAPSHOT_UTF8_BYTES: usize = MAX_CONTEXT_SNAPSHOT_CHARS * 4;
pub const RANK_SCHEMA_VERSION: u16 = 1;
pub const MAX_RANK_DEADLINE_MS: u16 = 45;
pub const MAX_RANK_CONTEXT_CHARS: usize = 64;
pub const MAX_RANK_CONTEXT_UTF8_BYTES: usize = MAX_RANK_CONTEXT_CHARS * 4;
pub const MAX_RANK_PINYIN_BYTES: usize = 64;
pub const MAX_RANK_SYLLABLES: usize = 16;
pub const MAX_RANK_CANDIDATES: usize = 16;
pub const LEGACY_MAX_RANK_CANDIDATE_CHARS: usize = 8;
pub const MAX_RANK_CANDIDATE_CHARS: usize = 12;
pub const MAX_RANK_CANDIDATE_UTF8_BYTES: usize = MAX_RANK_CANDIDATE_CHARS * 4;
pub const MAX_MODEL_ID_BYTES: usize = 64;
pub const MAX_MODEL_VERSION_BYTES: usize = 32;
pub const DECODE_SCHEMA_VERSION: u16 = 1;
pub const LEXICON_SCHEMA_VERSION: u16 = 2;
pub const DECODER_SCHEMA_VERSION: u16 = 1;
pub const MAX_DECODE_DEADLINE_MS: u16 = 45;
pub const MAX_DECODE_PINYIN_BYTES: usize = 64;
pub const MAX_DECODE_CONTEXT_CHARS: usize = 64;
pub const MAX_DECODE_CONTEXT_UTF8_BYTES: usize = MAX_DECODE_CONTEXT_CHARS * 4;
pub const MAX_DECODE_PREFIX_CHARS: usize = 64;
pub const MAX_DECODE_PREFIX_UTF8_BYTES: usize = MAX_DECODE_PREFIX_CHARS * 4;
/// Explicit ASCII typed right after the raw pinyin (for example `GB` in `jishiGB`).
pub const MAX_DECODE_RIGHT_CONTEXT_BYTES: usize = 32;
/// Document text right of the caret (for example `文档` when `jiekou` is typed in front of it).
pub const MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_CHARS: usize = 8;
pub const MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_UTF8_BYTES: usize =
    MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_CHARS * 4;
pub const MAX_DECODE_CANDIDATES: usize = MAX_CANDIDATES;
pub const MAX_DECODE_CANDIDATE_CHARS: usize = 64;
pub const MAX_DECODE_CANDIDATE_UTF8_BYTES: usize = MAX_DECODE_CANDIDATE_CHARS * 4;
pub const MAX_DECODE_CORRECTED_SYLLABLE_BYTES: usize = 16;

const RANK_REQUEST_FIXED_BYTES: usize = 28;
const RANK_CANDIDATE_FIXED_BYTES: usize = 20;
const RANK_RESPONSE_FIXED_BYTES: usize = 32;
const RANK_SCORE_BYTES: usize = 12;
const DECODE_REQUEST_FIXED_BYTES: usize = 56;
const DECODE_RESPONSE_FIXED_BYTES: usize = 72;
const DECODE_CANDIDATE_FIXED_BYTES: usize = 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum MessageKind {
    Hello = 1,
    HelloAck = 2,
    Health = 3,
    HealthAck = 4,
    RankRequest = 10,
    RankResponse = 11,
    NextWordRequest = 12,
    NextWordResponse = 13,
    Cancel = 14,
    Error = 15,
    ShutdownRequest = 16,
    ShutdownAck = 17,
    DecodeRequest = 18,
    DecodeResponse = 19,
    CandidateFeedbackRequest = 20,
    CandidateFeedbackResponse = 21,
    InputConfigGet = 22,
    InputConfigUpdate = 23,
    InputConfigSnapshot = 24,
    FrontendStatusUpdate = 25,
    FrontendCommand = 26,
    ContextSnapshotUpdate = 27,
    ContextRankRequest = 28,
    ContextRankResponse = 29,
    CandidateUiUpdate = 30,
    CandidateUiAck = 31,
    CandidateUiActionWait = 32,
    CandidateUiAction = 33,
}

impl TryFrom<u16> for MessageKind {
    type Error = ProtocolError;

    fn try_from(value: u16) -> Result<Self, ProtocolError> {
        match value {
            1 => Ok(Self::Hello),
            2 => Ok(Self::HelloAck),
            3 => Ok(Self::Health),
            4 => Ok(Self::HealthAck),
            10 => Ok(Self::RankRequest),
            11 => Ok(Self::RankResponse),
            12 => Ok(Self::NextWordRequest),
            13 => Ok(Self::NextWordResponse),
            14 => Ok(Self::Cancel),
            15 => Ok(Self::Error),
            16 => Ok(Self::ShutdownRequest),
            17 => Ok(Self::ShutdownAck),
            18 => Ok(Self::DecodeRequest),
            19 => Ok(Self::DecodeResponse),
            20 => Ok(Self::CandidateFeedbackRequest),
            21 => Ok(Self::CandidateFeedbackResponse),
            22 => Ok(Self::InputConfigGet),
            23 => Ok(Self::InputConfigUpdate),
            24 => Ok(Self::InputConfigSnapshot),
            25 => Ok(Self::FrontendStatusUpdate),
            26 => Ok(Self::FrontendCommand),
            27 => Ok(Self::ContextSnapshotUpdate),
            28 => Ok(Self::ContextRankRequest),
            29 => Ok(Self::ContextRankResponse),
            30 => Ok(Self::CandidateUiUpdate),
            31 => Ok(Self::CandidateUiAck),
            32 => Ok(Self::CandidateUiActionWait),
            33 => Ok(Self::CandidateUiAction),
            other => Err(ProtocolError::UnknownMessageKind(other)),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrameHeader {
    pub protocol_major: u16,
    pub protocol_minor: u16,
    pub kind: MessageKind,
    pub flags: u16,
    pub payload_len: u32,
    pub session_nonce: u64,
    pub request_id: u64,
    pub context_id: u64,
    pub generation: u64,
}

impl FrameHeader {
    pub fn new(
        kind: MessageKind,
        payload_len: usize,
        session_nonce: u64,
        request_id: u64,
        context_id: u64,
        generation: u64,
    ) -> Result<Self, ProtocolError> {
        Self::new_with_minor(
            PROTOCOL_MINOR,
            kind,
            payload_len,
            session_nonce,
            request_id,
            context_id,
            generation,
        )
    }

    pub fn new_with_minor(
        protocol_minor: u16,
        kind: MessageKind,
        payload_len: usize,
        session_nonce: u64,
        request_id: u64,
        context_id: u64,
        generation: u64,
    ) -> Result<Self, ProtocolError> {
        validate_payload_len(payload_len)?;
        Ok(Self {
            protocol_major: PROTOCOL_MAJOR,
            protocol_minor,
            kind,
            flags: 0,
            payload_len: u32::try_from(payload_len)
                .map_err(|_| ProtocolError::PayloadTooLarge(payload_len))?,
            session_nonce,
            request_id,
            context_id,
            generation,
        })
    }

    pub fn new_p2p_v2(
        kind: MessageKind,
        payload_len: usize,
        session_nonce: u64,
        request_id: u64,
        context_id: u64,
        generation: u64,
    ) -> Result<Self, ProtocolError> {
        validate_payload_len(payload_len)?;
        Ok(Self {
            protocol_major: P2P_QUIC_PROTOCOL_MAJOR,
            protocol_minor: P2P_QUIC_PROTOCOL_MINOR,
            kind,
            flags: 0,
            payload_len: u32::try_from(payload_len)
                .map_err(|_| ProtocolError::PayloadTooLarge(payload_len))?,
            session_nonce,
            request_id,
            context_id,
            generation,
        })
    }

    fn encode_unchecked_bytes(&self) -> [u8; HEADER_BYTES] {
        let mut output = [0_u8; HEADER_BYTES];
        output[0..4].copy_from_slice(&MAGIC);
        put_u16(&mut output, 4, self.protocol_major);
        put_u16(&mut output, 6, self.protocol_minor);
        put_u16(&mut output, 8, self.kind as u16);
        put_u16(&mut output, 10, self.flags);
        put_u32(&mut output, 12, self.payload_len);
        put_u64(&mut output, 16, self.session_nonce);
        put_u64(&mut output, 24, self.request_id);
        put_u64(&mut output, 32, self.context_id);
        put_u64(&mut output, 40, self.generation);
        output
    }

    pub fn encode(&self) -> Result<[u8; HEADER_BYTES], ProtocolError> {
        self.validate()?;
        Ok(self.encode_unchecked_bytes())
    }

    pub fn encode_p2p_v2(&self) -> Result<[u8; HEADER_BYTES], ProtocolError> {
        self.validate_p2p_v2()?;
        Ok(self.encode_unchecked_bytes())
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        if input.len() < HEADER_BYTES {
            return Err(ProtocolError::TruncatedHeader(input.len()));
        }
        if input[0..4] != MAGIC {
            return Err(ProtocolError::BadMagic);
        }
        let protocol_major = get_u16(input, 4);
        let protocol_minor = get_u16(input, 6);
        if protocol_major != PROTOCOL_MAJOR {
            return Err(ProtocolError::IncompatibleMajor(protocol_major));
        }
        if protocol_minor > PROTOCOL_MINOR {
            return Err(ProtocolError::UnsupportedMinor(protocol_minor));
        }
        let kind = MessageKind::try_from(get_u16(input, 8))?;
        let flags = get_u16(input, 10);
        if flags != 0 {
            return Err(ProtocolError::UnknownFlags(flags));
        }
        let header = Self {
            protocol_major,
            protocol_minor,
            kind,
            flags,
            payload_len: get_u32(input, 12),
            session_nonce: get_u64(input, 16),
            request_id: get_u64(input, 24),
            context_id: get_u64(input, 32),
            generation: get_u64(input, 40),
        };
        header.validate()?;
        Ok(header)
    }

    /// Strictly decodes a P2P QUIC `CNIP` v2 header locking `(major, minor) == (2, 0)` LE.
    pub fn decode_p2p_v2(input: &[u8]) -> Result<Self, ProtocolError> {
        if input.len() < HEADER_BYTES {
            return Err(ProtocolError::TruncatedHeader(input.len()));
        }
        if input[0..4] != MAGIC {
            return Err(ProtocolError::BadMagic);
        }
        let protocol_major = get_u16(input, 4);
        let protocol_minor = get_u16(input, 6);
        if protocol_major != P2P_QUIC_PROTOCOL_MAJOR {
            return Err(ProtocolError::IncompatibleMajor(protocol_major));
        }
        if protocol_minor != P2P_QUIC_PROTOCOL_MINOR {
            return Err(ProtocolError::UnsupportedMinor(protocol_minor));
        }
        let kind = MessageKind::try_from(get_u16(input, 8))?;
        let flags = get_u16(input, 10);
        if flags != 0 {
            return Err(ProtocolError::UnknownFlags(flags));
        }
        let header = Self {
            protocol_major,
            protocol_minor,
            kind,
            flags,
            payload_len: get_u32(input, 12),
            session_nonce: get_u64(input, 16),
            request_id: get_u64(input, 24),
            context_id: get_u64(input, 32),
            generation: get_u64(input, 40),
        };
        header.validate_p2p_v2()?;
        Ok(header)
    }

    fn validate(&self) -> Result<(), ProtocolError> {
        if self.protocol_major != PROTOCOL_MAJOR {
            return Err(ProtocolError::IncompatibleMajor(self.protocol_major));
        }
        if self.protocol_minor > PROTOCOL_MINOR {
            return Err(ProtocolError::UnsupportedMinor(self.protocol_minor));
        }
        if self.flags != 0 {
            return Err(ProtocolError::UnknownFlags(self.flags));
        }
        validate_payload_len(
            usize::try_from(self.payload_len)
                .map_err(|_| ProtocolError::PayloadTooLarge(usize::MAX))?,
        )
    }

    fn validate_p2p_v2(&self) -> Result<(), ProtocolError> {
        if self.protocol_major != P2P_QUIC_PROTOCOL_MAJOR {
            return Err(ProtocolError::IncompatibleMajor(self.protocol_major));
        }
        if self.protocol_minor != P2P_QUIC_PROTOCOL_MINOR {
            return Err(ProtocolError::UnsupportedMinor(self.protocol_minor));
        }
        if self.flags != 0 {
            return Err(ProtocolError::UnknownFlags(self.flags));
        }
        validate_payload_len(
            usize::try_from(self.payload_len)
                .map_err(|_| ProtocolError::PayloadTooLarge(usize::MAX))?,
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Frame {
    pub header: FrameHeader,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn new(
        kind: MessageKind,
        payload: Vec<u8>,
        session_nonce: u64,
        request_id: u64,
        context_id: u64,
        generation: u64,
    ) -> Result<Self, ProtocolError> {
        Self::new_with_minor(
            PROTOCOL_MINOR,
            kind,
            payload,
            session_nonce,
            request_id,
            context_id,
            generation,
        )
    }

    pub fn new_with_minor(
        protocol_minor: u16,
        kind: MessageKind,
        payload: Vec<u8>,
        session_nonce: u64,
        request_id: u64,
        context_id: u64,
        generation: u64,
    ) -> Result<Self, ProtocolError> {
        let header = FrameHeader::new_with_minor(
            protocol_minor,
            kind,
            payload.len(),
            session_nonce,
            request_id,
            context_id,
            generation,
        )?;
        Ok(Self { header, payload })
    }

    pub fn new_p2p_v2(
        kind: MessageKind,
        payload: Vec<u8>,
        session_nonce: u64,
        request_id: u64,
        context_id: u64,
        generation: u64,
    ) -> Result<Self, ProtocolError> {
        let header = FrameHeader::new_p2p_v2(
            kind,
            payload.len(),
            session_nonce,
            request_id,
            context_id,
            generation,
        )?;
        Ok(Self { header, payload })
    }

    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        if usize::try_from(self.header.payload_len).ok() != Some(self.payload.len()) {
            return Err(ProtocolError::PayloadLengthMismatch {
                declared: self.header.payload_len,
                actual: self.payload.len(),
            });
        }
        let header = self.header.encode()?;
        let mut output = Vec::with_capacity(HEADER_BYTES + self.payload.len());
        output.extend_from_slice(&header);
        output.extend_from_slice(&self.payload);
        Ok(output)
    }

    pub fn encode_p2p_v2(&self) -> Result<Vec<u8>, ProtocolError> {
        if usize::try_from(self.header.payload_len).ok() != Some(self.payload.len()) {
            return Err(ProtocolError::PayloadLengthMismatch {
                declared: self.header.payload_len,
                actual: self.payload.len(),
            });
        }
        let header = self.header.encode_p2p_v2()?;
        let mut output = Vec::with_capacity(HEADER_BYTES + self.payload.len());
        output.extend_from_slice(&header);
        output.extend_from_slice(&self.payload);
        Ok(output)
    }

    pub fn decode_p2p_v2(input: &[u8]) -> Result<Self, ProtocolError> {
        let header = FrameHeader::decode_p2p_v2(input)?;
        let payload = input[HEADER_BYTES..].to_vec();
        if usize::try_from(header.payload_len).ok() != Some(payload.len()) {
            return Err(ProtocolError::PayloadLengthMismatch {
                declared: header.payload_len,
                actual: payload.len(),
            });
        }
        Ok(Self { header, payload })
    }
}

/// 4-byte Little-Endian payload for `MessageKind::Cancel` (`14`) on P2P QUIC datagrams.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CancelPayload {
    pub canceled_request_kind: u16,
    pub reason_code: u16,
}

impl CancelPayload {
    #[must_use]
    pub fn encode(&self) -> [u8; CANCEL_PAYLOAD_BYTES] {
        let mut out = [0_u8; CANCEL_PAYLOAD_BYTES];
        put_u16(&mut out, 0, self.canceled_request_kind);
        put_u16(&mut out, 2, self.reason_code);
        out
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        if input.len() != CANCEL_PAYLOAD_BYTES {
            return Err(ProtocolError::PayloadLengthMismatch {
                declared: CANCEL_PAYLOAD_BYTES as u32,
                actual: input.len(),
            });
        }
        Ok(Self {
            canceled_request_kind: get_u16(input, 0),
            reason_code: get_u16(input, 2),
        })
    }
}

#[derive(Debug, Default)]
pub struct FrameDecoder {
    buffered: Vec<u8>,
}

impl FrameDecoder {
    #[must_use]
    pub fn buffered_len(&self) -> usize {
        self.buffered.len()
    }

    pub fn push(&mut self, input: &[u8]) -> Result<Vec<Frame>, ProtocolError> {
        let new_len = self
            .buffered
            .len()
            .checked_add(input.len())
            .ok_or(ProtocolError::BufferLimitExceeded(usize::MAX))?;
        if new_len > MAX_BUFFERED_BYTES {
            self.buffered.clear();
            return Err(ProtocolError::BufferLimitExceeded(new_len));
        }
        self.buffered.extend_from_slice(input);

        let mut frames = Vec::new();
        loop {
            if self.buffered.len() < HEADER_BYTES {
                break;
            }
            let header = FrameHeader::decode(&self.buffered[..HEADER_BYTES])?;
            let payload_len = usize::try_from(header.payload_len)
                .map_err(|_| ProtocolError::PayloadTooLarge(usize::MAX))?;
            let frame_len = HEADER_BYTES
                .checked_add(payload_len)
                .ok_or(ProtocolError::PayloadTooLarge(payload_len))?;
            if self.buffered.len() < frame_len {
                break;
            }
            let payload = self.buffered[HEADER_BYTES..frame_len].to_vec();
            self.buffered.drain(..frame_len);
            frames.push(Frame { header, payload });
        }
        Ok(frames)
    }

    pub fn finish(self) -> Result<(), ProtocolError> {
        if self.buffered.is_empty() {
            Ok(())
        } else {
            Err(ProtocolError::TruncatedFrame(self.buffered.len()))
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Hello {
    pub max_frame_bytes: u32,
    pub capabilities: u64,
    pub process_id: u32,
    pub session_id: u32,
    pub build_id: [u8; 16],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HelloAck {
    pub status: u16,
    pub selected_minor: u16,
    pub max_frame_bytes: u32,
    pub capabilities: u64,
    pub session_nonce: u64,
    pub process_id: u32,
    pub session_id: u32,
    pub build_id: [u8; 16],
    pub engine_generation_id: Option<[u8; 32]>,
}

impl HelloAck {
    pub const LEGACY_PAYLOAD_BYTES: usize = 48;
    pub const PAYLOAD_BYTES: usize = 80;

    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        self.encode_for_minor(PROTOCOL_MINOR)
    }

    pub fn encode_for_minor(&self, protocol_minor: u16) -> Result<Vec<u8>, ProtocolError> {
        validate_protocol_minor(protocol_minor)?;
        let max_frame = usize::try_from(self.max_frame_bytes)
            .map_err(|_| ProtocolError::InvalidHelloLimit(self.max_frame_bytes))?;
        if self.status == 0
            && (!(HEADER_BYTES + Hello::PAYLOAD_BYTES..=MAX_FRAME_BYTES).contains(&max_frame)
                || self.session_nonce == 0
                || self.selected_minor > PROTOCOL_MINOR)
        {
            return Err(ProtocolError::InvalidHelloAck);
        }
        let payload_bytes = if protocol_minor == 0 {
            Self::LEGACY_PAYLOAD_BYTES
        } else {
            Self::PAYLOAD_BYTES
        };
        let mut output = vec![0_u8; payload_bytes];
        put_u16(&mut output, 0, self.status);
        put_u16(&mut output, 2, self.selected_minor);
        put_u32(&mut output, 4, self.max_frame_bytes);
        put_u64(&mut output, 8, self.capabilities);
        put_u64(&mut output, 16, self.session_nonce);
        put_u32(&mut output, 24, self.process_id);
        put_u32(&mut output, 28, self.session_id);
        output[32..48].copy_from_slice(&self.build_id);
        if protocol_minor > 0
            && let Some(engine_generation_id) = self.engine_generation_id
        {
            output[48..80].copy_from_slice(&engine_generation_id);
        }
        Ok(output)
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        Self::decode_for_minor(input, PROTOCOL_MINOR)
    }

    pub fn decode_for_minor(input: &[u8], protocol_minor: u16) -> Result<Self, ProtocolError> {
        validate_protocol_minor(protocol_minor)?;
        let expected = if protocol_minor == 0 {
            Self::LEGACY_PAYLOAD_BYTES
        } else {
            Self::PAYLOAD_BYTES
        };
        if input.len() != expected {
            return Err(ProtocolError::InvalidPayloadLength {
                kind: MessageKind::HelloAck,
                expected,
                actual: input.len(),
            });
        }
        let value = Self {
            status: get_u16(input, 0),
            selected_minor: get_u16(input, 2),
            max_frame_bytes: get_u32(input, 4),
            capabilities: get_u64(input, 8),
            session_nonce: get_u64(input, 16),
            process_id: get_u32(input, 24),
            session_id: get_u32(input, 28),
            build_id: input[32..48]
                .try_into()
                .expect("validated fixed-width build id"),
            engine_generation_id: if protocol_minor == 0
                || input[48..80].iter().all(|byte| *byte == 0)
            {
                None
            } else {
                Some(
                    input[48..80]
                        .try_into()
                        .expect("validated fixed-width engine generation"),
                )
            },
        };
        value.encode_for_minor(protocol_minor)?;
        Ok(value)
    }
}

impl Hello {
    pub const PAYLOAD_BYTES: usize = 36;

    pub fn encode(&self) -> Result<[u8; Self::PAYLOAD_BYTES], ProtocolError> {
        let max_frame = usize::try_from(self.max_frame_bytes)
            .map_err(|_| ProtocolError::InvalidHelloLimit(self.max_frame_bytes))?;
        if !(HEADER_BYTES + Self::PAYLOAD_BYTES..=MAX_FRAME_BYTES).contains(&max_frame) {
            return Err(ProtocolError::InvalidHelloLimit(self.max_frame_bytes));
        }
        let mut output = [0_u8; Self::PAYLOAD_BYTES];
        put_u32(&mut output, 0, self.max_frame_bytes);
        put_u64(&mut output, 4, self.capabilities);
        put_u32(&mut output, 12, self.process_id);
        put_u32(&mut output, 16, self.session_id);
        output[20..36].copy_from_slice(&self.build_id);
        Ok(output)
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        if input.len() != Self::PAYLOAD_BYTES {
            return Err(ProtocolError::InvalidPayloadLength {
                kind: MessageKind::Hello,
                expected: Self::PAYLOAD_BYTES,
                actual: input.len(),
            });
        }
        let value = Self {
            max_frame_bytes: get_u32(input, 0),
            capabilities: get_u64(input, 4),
            process_id: get_u32(input, 12),
            session_id: get_u32(input, 16),
            build_id: input[20..36]
                .try_into()
                .expect("validated fixed-width build id"),
        };
        value.encode()?;
        Ok(value)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Health {
    pub client_ticks: u64,
}

impl Health {
    pub const PAYLOAD_BYTES: usize = 8;

    #[must_use]
    pub fn encode(self) -> [u8; Self::PAYLOAD_BYTES] {
        self.client_ticks.to_le_bytes()
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        if input.len() != Self::PAYLOAD_BYTES {
            return Err(ProtocolError::InvalidPayloadLength {
                kind: MessageKind::Health,
                expected: Self::PAYLOAD_BYTES,
                actual: input.len(),
            });
        }
        Ok(Self {
            client_ticks: u64::from_le_bytes(
                input
                    .try_into()
                    .expect("validated fixed-width health value"),
            ),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum InputConfigField {
    Mode = 1,
    FullWidthPunctuation = 2,
    ShiftToggle = 3,
    Traditional = 4,
}

impl TryFrom<u8> for InputConfigField {
    type Error = ProtocolError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Mode),
            2 => Ok(Self::FullWidthPunctuation),
            3 => Ok(Self::ShiftToggle),
            4 => Ok(Self::Traditional),
            _ => Err(ProtocolError::InvalidInputConfig("unknown field")),
        }
    }
}

/// An absolute configuration mutation. Absolute values avoid lost updates when multiple TIP
/// processes have snapshots from different revisions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InputConfigCommand {
    pub field: InputConfigField,
    pub enabled: bool,
}

impl InputConfigCommand {
    pub const PAYLOAD_BYTES: usize = 8;

    #[must_use]
    pub fn encode(self) -> [u8; Self::PAYLOAD_BYTES] {
        let mut output = [0_u8; Self::PAYLOAD_BYTES];
        put_u16(&mut output, 0, INPUT_CONFIG_SCHEMA_VERSION);
        output[2] = self.field as u8;
        output[3] = u8::from(self.enabled);
        output
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        if input.len() != Self::PAYLOAD_BYTES {
            return Err(ProtocolError::InvalidPayloadLength {
                kind: MessageKind::InputConfigUpdate,
                expected: Self::PAYLOAD_BYTES,
                actual: input.len(),
            });
        }
        if get_u16(input, 0) != INPUT_CONFIG_SCHEMA_VERSION || input[3] > 1 || input[4..8] != [0; 4]
        {
            return Err(ProtocolError::InvalidInputConfig(
                "unsupported schema, value, or reserved bytes",
            ));
        }
        Ok(Self {
            field: InputConfigField::try_from(input[2])?,
            enabled: input[3] != 0,
        })
    }
}

/// Host-authoritative snapshot cached by each TIP instance.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InputConfigSnapshot {
    pub revision: u64,
    pub flags: u16,
}

impl Default for InputConfigSnapshot {
    fn default() -> Self {
        Self {
            revision: 1,
            flags: INPUT_CONFIG_FLAG_CHINESE_MODE
                | INPUT_CONFIG_FLAG_FULL_WIDTH_PUNCTUATION
                | INPUT_CONFIG_FLAG_SHIFT_TOGGLE,
        }
    }
}

impl InputConfigSnapshot {
    pub const PAYLOAD_BYTES: usize = 16;

    pub fn encode(self) -> Result<[u8; Self::PAYLOAD_BYTES], ProtocolError> {
        self.validate()?;
        let mut output = [0_u8; Self::PAYLOAD_BYTES];
        put_u16(&mut output, 0, INPUT_CONFIG_SCHEMA_VERSION);
        put_u16(&mut output, 2, self.flags);
        put_u64(&mut output, 8, self.revision);
        Ok(output)
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        if input.len() != Self::PAYLOAD_BYTES {
            return Err(ProtocolError::InvalidPayloadLength {
                kind: MessageKind::InputConfigSnapshot,
                expected: Self::PAYLOAD_BYTES,
                actual: input.len(),
            });
        }
        if get_u16(input, 0) != INPUT_CONFIG_SCHEMA_VERSION || input[4..8] != [0; 4] {
            return Err(ProtocolError::InvalidInputConfig(
                "unsupported snapshot schema or reserved bytes",
            ));
        }
        let snapshot = Self {
            flags: get_u16(input, 2),
            revision: get_u64(input, 8),
        };
        snapshot.validate()?;
        Ok(snapshot)
    }

    pub fn validate(self) -> Result<(), ProtocolError> {
        if self.revision == 0 || self.flags & !INPUT_CONFIG_KNOWN_FLAGS != 0 {
            Err(ProtocolError::InvalidInputConfig(
                "zero revision or unknown flags",
            ))
        } else {
            Ok(())
        }
    }

    #[must_use]
    pub const fn chinese_mode(self) -> bool {
        self.flags & INPUT_CONFIG_FLAG_CHINESE_MODE != 0
    }

    #[must_use]
    pub const fn full_width_punctuation(self) -> bool {
        self.flags & INPUT_CONFIG_FLAG_FULL_WIDTH_PUNCTUATION != 0
    }

    #[must_use]
    pub const fn shift_toggle(self) -> bool {
        self.flags & INPUT_CONFIG_FLAG_SHIFT_TOGGLE != 0
    }

    pub const fn traditional(self) -> bool {
        self.flags & INPUT_CONFIG_FLAG_TRADITIONAL != 0
    }

    pub fn encode_for_minor(
        mut self,
        minor: u16,
    ) -> Result<[u8; Self::PAYLOAD_BYTES], ProtocolError> {
        validate_protocol_minor(minor)?;
        if minor < OUTPUT_SCRIPT_PROTOCOL_MINOR {
            self.flags &= !INPUT_CONFIG_FLAG_TRADITIONAL;
        }
        self.encode()
    }
}

/// One foreground TIP session's view of input state. The host keys it by the kernel-authenticated
/// pipe client process plus `thread_id` and `session_id`; it never turns session-local mode into a
/// global setting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrontendStatusPayload {
    pub flags: u16,
    pub process_id: u32,
    pub thread_id: u32,
    pub session_id: u64,
    pub revision: u64,
    /// Context-view HWND in the reporting TIP process, or zero for a windowless context.
    pub host_window: u64,
}

/// Cumulative typing counters of one frontend session, starting at zero on activation. They carry
/// counts and durations only, never text; both wrap, so the host works with wrapping differences.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TypingCounters {
    /// Committed output units: one per Han character or other symbol, one per ASCII word or number.
    pub units: u32,
    /// Milliseconds from composition start to commit, summed over the counted commits.
    pub composing_ms: u32,
}

impl FrontendStatusPayload {
    pub const PAYLOAD_BYTES: usize = 40;
    pub const TYPING_PAYLOAD_BYTES: usize = 48;

    /// The status followed by typing counters. Only sent after the control Hello negotiated
    /// `CAPABILITY_TYPING_STATS`, so hosts without it keep receiving the 40-byte schema.
    pub fn encode_with_typing(
        self,
        typing: TypingCounters,
    ) -> Result<[u8; Self::TYPING_PAYLOAD_BYTES], ProtocolError> {
        let status = self.encode()?;
        let mut output = [0_u8; Self::TYPING_PAYLOAD_BYTES];
        output[..Self::PAYLOAD_BYTES].copy_from_slice(&status);
        put_u16(&mut output, 0, FRONTEND_STATUS_TYPING_SCHEMA_VERSION);
        put_u32(&mut output, 40, typing.units);
        put_u32(&mut output, 44, typing.composing_ms);
        Ok(output)
    }

    /// Accepts the plain status or the status with typing counters.
    pub fn decode_with_typing(
        input: &[u8],
    ) -> Result<(Self, Option<TypingCounters>), ProtocolError> {
        if input.len() != Self::TYPING_PAYLOAD_BYTES {
            return Self::decode(input).map(|status| (status, None));
        }
        if get_u16(input, 0) != FRONTEND_STATUS_TYPING_SCHEMA_VERSION {
            return Err(ProtocolError::InvalidFrontendStatus(
                "unsupported status schema or reserved bytes",
            ));
        }
        let mut status = [0_u8; Self::PAYLOAD_BYTES];
        status.copy_from_slice(&input[..Self::PAYLOAD_BYTES]);
        put_u16(&mut status, 0, FRONTEND_STATUS_SCHEMA_VERSION);
        let typing = TypingCounters {
            units: get_u32(input, 40),
            composing_ms: get_u32(input, 44),
        };
        Ok((Self::decode(&status)?, Some(typing)))
    }

    pub fn encode(self) -> Result<[u8; Self::PAYLOAD_BYTES], ProtocolError> {
        self.validate()?;
        let mut output = [0_u8; Self::PAYLOAD_BYTES];
        put_u16(&mut output, 0, FRONTEND_STATUS_SCHEMA_VERSION);
        put_u16(&mut output, 2, self.flags);
        put_u32(&mut output, 4, self.process_id);
        put_u32(&mut output, 8, self.thread_id);
        put_u64(&mut output, 16, self.session_id);
        put_u64(&mut output, 24, self.revision);
        put_u64(&mut output, 32, self.host_window);
        Ok(output)
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        if input.len() != Self::PAYLOAD_BYTES {
            return Err(ProtocolError::InvalidPayloadLength {
                kind: MessageKind::FrontendStatusUpdate,
                expected: Self::PAYLOAD_BYTES,
                actual: input.len(),
            });
        }
        if get_u16(input, 0) != FRONTEND_STATUS_SCHEMA_VERSION || input[12..16] != [0; 4] {
            return Err(ProtocolError::InvalidFrontendStatus(
                "unsupported status schema or reserved bytes",
            ));
        }
        let value = Self {
            flags: get_u16(input, 2),
            process_id: get_u32(input, 4),
            thread_id: get_u32(input, 8),
            session_id: get_u64(input, 16),
            revision: get_u64(input, 24),
            host_window: get_u64(input, 32),
        };
        value.validate()?;
        Ok(value)
    }

    pub fn validate(self) -> Result<(), ProtocolError> {
        if self.flags & !FRONTEND_STATUS_KNOWN_FLAGS != 0
            || self.process_id == 0
            || self.thread_id == 0
            || self.session_id == 0
            || self.revision == 0
        {
            Err(ProtocolError::InvalidFrontendStatus(
                "unknown flags or zero identity/revision",
            ))
        } else {
            Ok(())
        }
    }

    #[must_use]
    pub const fn active(self) -> bool {
        self.flags & FRONTEND_STATUS_FLAG_ACTIVE != 0
    }

    #[must_use]
    pub const fn focused(self) -> bool {
        self.flags & FRONTEND_STATUS_FLAG_FOCUSED != 0
    }

    #[must_use]
    pub const fn chinese_mode(self) -> bool {
        self.flags & FRONTEND_STATUS_FLAG_CHINESE_MODE != 0
    }

    #[must_use]
    pub const fn full_width_punctuation(self) -> bool {
        self.flags & FRONTEND_STATUS_FLAG_FULL_WIDTH_PUNCTUATION != 0
    }

    #[must_use]
    pub const fn shift_toggle(self) -> bool {
        self.flags & FRONTEND_STATUS_FLAG_SHIFT_TOGGLE != 0
    }

    pub const fn traditional(self) -> bool {
        self.flags & FRONTEND_STATUS_FLAG_TRADITIONAL != 0
    }

    pub const fn supports_script_switch(self) -> bool {
        self.flags & FRONTEND_STATUS_FLAG_SCRIPT_SWITCH != 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum FrontendCommandKind {
    None = 0,
    SetChinese = 1,
    SetDirect = 2,
    TogglePunctuation = 3,
    ToggleShift = 4,
    ToggleTraditional = 5,
}

impl TryFrom<u16> for FrontendCommandKind {
    type Error = ProtocolError;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::None),
            1 => Ok(Self::SetChinese),
            2 => Ok(Self::SetDirect),
            3 => Ok(Self::TogglePunctuation),
            4 => Ok(Self::ToggleShift),
            5 => Ok(Self::ToggleTraditional),
            _ => Err(ProtocolError::InvalidFrontendStatus("unknown command")),
        }
    }
}

/// At most one command is consumed by each status heartbeat. A zero command ID is valid only for
/// `None`; real commands are scoped to the exact activation session that reported the heartbeat.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrontendCommandPayload {
    pub kind: FrontendCommandKind,
    pub session_id: u64,
    pub command_id: u64,
}

impl FrontendCommandPayload {
    pub const PAYLOAD_BYTES: usize = 32;

    #[must_use]
    pub const fn none(session_id: u64) -> Self {
        Self {
            kind: FrontendCommandKind::None,
            session_id,
            command_id: 0,
        }
    }

    pub fn encode(self) -> Result<[u8; Self::PAYLOAD_BYTES], ProtocolError> {
        self.validate()?;
        let mut output = [0_u8; Self::PAYLOAD_BYTES];
        put_u16(&mut output, 0, FRONTEND_STATUS_SCHEMA_VERSION);
        put_u16(&mut output, 2, self.kind as u16);
        put_u64(&mut output, 8, self.session_id);
        put_u64(&mut output, 16, self.command_id);
        Ok(output)
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        if input.len() != Self::PAYLOAD_BYTES {
            return Err(ProtocolError::InvalidPayloadLength {
                kind: MessageKind::FrontendCommand,
                expected: Self::PAYLOAD_BYTES,
                actual: input.len(),
            });
        }
        if get_u16(input, 0) != FRONTEND_STATUS_SCHEMA_VERSION
            || input[4..8] != [0; 4]
            || input[24..32] != [0; 8]
        {
            return Err(ProtocolError::InvalidFrontendStatus(
                "unsupported command schema or reserved bytes",
            ));
        }
        let value = Self {
            kind: FrontendCommandKind::try_from(get_u16(input, 2))?,
            session_id: get_u64(input, 8),
            command_id: get_u64(input, 16),
        };
        value.validate()?;
        Ok(value)
    }

    fn validate(self) -> Result<(), ProtocolError> {
        if self.session_id == 0
            || (self.kind == FrontendCommandKind::None) != (self.command_id == 0)
        {
            Err(ProtocolError::InvalidFrontendStatus(
                "zero session or inconsistent command id",
            ))
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ContextSnapshotSource {
    DocumentSnapshot = 1,
    RollingCommit = 2,
    SuffixOnly = 3,
    Unavailable = 4,
    /// The frontend detected an explicit password/PIN input scope. The host may still perform
    /// stateless lexicon conversion, but must not use contextual or personalized ranking and must
    /// not retain an observation for learning or experiments.
    SensitiveBaseOnly = 5,
}

impl TryFrom<u8> for ContextSnapshotSource {
    type Error = ProtocolError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::DocumentSnapshot),
            2 => Ok(Self::RollingCommit),
            3 => Ok(Self::SuffixOnly),
            4 => Ok(Self::Unavailable),
            5 => Ok(Self::SensitiveBaseOnly),
            _ => Err(ProtocolError::InvalidContextSnapshot("unknown source")),
        }
    }
}

/// Bounded, memory-only document context sent before Decode on protocol minor 6 and newer.
///
/// The update is intentionally one-way and ordered on the data pipe. Older peers never negotiate
/// the capability and continue receiving the legacy 64-character context embedded in Decode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextSnapshotPayload {
    pub context_epoch: u64,
    pub revision: u64,
    pub source: ContextSnapshotSource,
    pub text: String,
}

impl ContextSnapshotPayload {
    const FIXED_BYTES: usize = 24;

    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        self.validate()?;
        let payload_len = Self::FIXED_BYTES
            .checked_add(self.text.len())
            .ok_or(ProtocolError::PayloadTooLarge(usize::MAX))?;
        validate_payload_len(payload_len)?;
        let mut output = vec![0_u8; Self::FIXED_BYTES];
        put_u16(&mut output, 0, CONTEXT_SNAPSHOT_SCHEMA_VERSION);
        output[2] = self.source as u8;
        put_u64(&mut output, 4, self.context_epoch);
        put_u64(&mut output, 12, self.revision);
        put_u16(
            &mut output,
            20,
            u16::try_from(self.text.len())
                .map_err(|_| ProtocolError::InvalidContextSnapshot("text length"))?,
        );
        output.extend_from_slice(self.text.as_bytes());
        Ok(output)
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        if input.len() < Self::FIXED_BYTES {
            return Err(ProtocolError::InvalidContextSnapshot(
                "truncated fixed header",
            ));
        }
        if get_u16(input, 0) != CONTEXT_SNAPSHOT_SCHEMA_VERSION
            || input[3] != 0
            || get_u16(input, 22) != 0
        {
            return Err(ProtocolError::InvalidContextSnapshot(
                "unsupported schema or reserved bytes",
            ));
        }
        let text_len = usize::from(get_u16(input, 20));
        let mut offset = Self::FIXED_BYTES;
        let text = take_utf8(input, &mut offset, text_len, "context snapshot")?.to_owned();
        if offset != input.len() {
            return Err(ProtocolError::InvalidContextSnapshot("trailing bytes"));
        }
        let value = Self {
            context_epoch: get_u64(input, 4),
            revision: get_u64(input, 12),
            source: ContextSnapshotSource::try_from(input[2])?,
            text,
        };
        value.validate()?;
        Ok(value)
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.context_epoch == 0 || self.revision == 0 {
            return Err(ProtocolError::InvalidContextSnapshot(
                "zero epoch or revision",
            ));
        }
        if self.text.chars().count() > MAX_CONTEXT_SNAPSHOT_CHARS
            || self.text.len() > MAX_CONTEXT_SNAPSHOT_UTF8_BYTES
        {
            return Err(ProtocolError::InvalidContextSnapshot("text length"));
        }
        if matches!(
            self.source,
            ContextSnapshotSource::Unavailable | ContextSnapshotSource::SensitiveBaseOnly
        ) && !self.text.is_empty()
        {
            return Err(ProtocolError::InvalidContextSnapshot(
                "non-context source with text",
            ));
        }
        Ok(())
    }
}

/// Privacy-preserving learning signal emitted only after a selected candidate was committed.
/// It deliberately carries no pinyin, candidate text, or surrounding document text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CandidateFeedbackRequestPayload {
    pub stable_id: u64,
}

impl CandidateFeedbackRequestPayload {
    pub const PAYLOAD_BYTES: usize = 16;
    const SCHEMA_VERSION: u16 = 1;

    pub fn encode(self) -> Result<[u8; Self::PAYLOAD_BYTES], ProtocolError> {
        if self.stable_id == 0 {
            return Err(ProtocolError::InvalidCandidateFeedback(
                "zero stable candidate ID",
            ));
        }
        let mut output = [0_u8; Self::PAYLOAD_BYTES];
        put_u16(&mut output, 0, Self::SCHEMA_VERSION);
        put_u64(&mut output, 8, self.stable_id);
        Ok(output)
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        if input.len() != Self::PAYLOAD_BYTES {
            return Err(ProtocolError::InvalidPayloadLength {
                kind: MessageKind::CandidateFeedbackRequest,
                expected: Self::PAYLOAD_BYTES,
                actual: input.len(),
            });
        }
        if get_u16(input, 0) != Self::SCHEMA_VERSION || input[2..8] != [0; 6] {
            return Err(ProtocolError::InvalidCandidateFeedback(
                "unsupported schema or non-zero reserved bytes",
            ));
        }
        let value = Self {
            stable_id: get_u64(input, 8),
        };
        value.encode()?;
        Ok(value)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum CandidateFeedbackOutcome {
    Updated = 0,
    SuppressedDisabled = 1,
    UnknownCandidate = 2,
    PersistFailed = 3,
}

impl TryFrom<u8> for CandidateFeedbackOutcome {
    type Error = ProtocolError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Updated),
            1 => Ok(Self::SuppressedDisabled),
            2 => Ok(Self::UnknownCandidate),
            3 => Ok(Self::PersistFailed),
            _ => Err(ProtocolError::InvalidCandidateFeedback(
                "unknown feedback outcome",
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CandidateFeedbackResponsePayload {
    pub outcome: CandidateFeedbackOutcome,
}

impl CandidateFeedbackResponsePayload {
    pub const PAYLOAD_BYTES: usize = 8;
    const SCHEMA_VERSION: u16 = 1;

    #[must_use]
    pub fn encode(self) -> [u8; Self::PAYLOAD_BYTES] {
        let mut output = [0_u8; Self::PAYLOAD_BYTES];
        put_u16(&mut output, 0, Self::SCHEMA_VERSION);
        output[2] = self.outcome as u8;
        output
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        if input.len() != Self::PAYLOAD_BYTES {
            return Err(ProtocolError::InvalidPayloadLength {
                kind: MessageKind::CandidateFeedbackResponse,
                expected: Self::PAYLOAD_BYTES,
                actual: input.len(),
            });
        }
        if get_u16(input, 0) != Self::SCHEMA_VERSION || input[3..8] != [0; 5] {
            return Err(ProtocolError::InvalidCandidateFeedback(
                "unsupported schema or non-zero reserved bytes",
            ));
        }
        Ok(Self {
            outcome: CandidateFeedbackOutcome::try_from(input[2])?,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RankCandidatePayload {
    pub stable_id: u64,
    pub text: String,
    pub base_score: f32,
    pub base_rank: u8,
    pub consumed_input_bytes: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RankRequestPayload {
    pub context_epoch: u64,
    pub pool_revision: u64,
    pub deadline_ms: u16,
    pub syllable_count: u8,
    pub normalized_pinyin: String,
    pub left_context: String,
    pub candidates: Vec<RankCandidatePayload>,
}

impl RankRequestPayload {
    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        self.validate()?;
        let pinyin = self.normalized_pinyin.as_bytes();
        let context = self.left_context.as_bytes();
        let candidate_bytes = self
            .candidates
            .iter()
            .try_fold(0_usize, |total, candidate| {
                total
                    .checked_add(RANK_CANDIDATE_FIXED_BYTES + candidate.text.len())
                    .ok_or(ProtocolError::PayloadTooLarge(usize::MAX))
            })?;
        let payload_len = RANK_REQUEST_FIXED_BYTES
            .checked_add(pinyin.len())
            .and_then(|value| value.checked_add(context.len()))
            .and_then(|value| value.checked_add(candidate_bytes))
            .ok_or(ProtocolError::PayloadTooLarge(usize::MAX))?;
        validate_payload_len(payload_len)?;
        let mut output = vec![0_u8; RANK_REQUEST_FIXED_BYTES];
        put_u16(&mut output, 0, RANK_SCHEMA_VERSION);
        put_u16(&mut output, 2, self.deadline_ms);
        put_u64(&mut output, 4, self.context_epoch);
        put_u64(&mut output, 12, self.pool_revision);
        put_u16(
            &mut output,
            20,
            u16::try_from(pinyin.len())
                .map_err(|_| ProtocolError::InvalidRankRequest("pinyin length"))?,
        );
        put_u16(
            &mut output,
            22,
            u16::try_from(context.len())
                .map_err(|_| ProtocolError::InvalidRankRequest("context length"))?,
        );
        output[24] = u8::try_from(self.candidates.len())
            .map_err(|_| ProtocolError::InvalidRankRequest("candidate count"))?;
        output[25] = self.syllable_count;
        output.extend_from_slice(pinyin);
        output.extend_from_slice(context);
        for candidate in &self.candidates {
            let start = output.len();
            output.resize(start + RANK_CANDIDATE_FIXED_BYTES, 0);
            put_u64(&mut output, start, candidate.stable_id);
            put_u32(&mut output, start + 8, candidate.base_score.to_bits());
            output[start + 12] = candidate.base_rank;
            put_u16(&mut output, start + 14, candidate.consumed_input_bytes);
            put_u16(
                &mut output,
                start + 16,
                u16::try_from(candidate.text.len())
                    .map_err(|_| ProtocolError::InvalidRankRequest("candidate text length"))?,
            );
            output.extend_from_slice(candidate.text.as_bytes());
        }
        Ok(output)
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        if input.len() < RANK_REQUEST_FIXED_BYTES {
            return Err(ProtocolError::InvalidRankRequest("truncated fixed header"));
        }
        if get_u16(input, 0) != RANK_SCHEMA_VERSION {
            return Err(ProtocolError::InvalidRankRequest("schema version"));
        }
        if get_u16(input, 26) != 0 {
            return Err(ProtocolError::InvalidRankRequest("reserved bits"));
        }
        let pinyin_len = usize::from(get_u16(input, 20));
        let context_len = usize::from(get_u16(input, 22));
        let candidate_count = usize::from(input[24]);
        let mut offset = RANK_REQUEST_FIXED_BYTES;
        let normalized_pinyin = take_utf8(input, &mut offset, pinyin_len, "pinyin")?.to_owned();
        let left_context = take_utf8(input, &mut offset, context_len, "context")?.to_owned();
        let mut candidates = Vec::with_capacity(candidate_count);
        for _ in 0..candidate_count {
            let fixed = take_bytes(
                input,
                &mut offset,
                RANK_CANDIDATE_FIXED_BYTES,
                "candidate header",
            )?;
            if fixed[13] != 0 || get_u16(fixed, 18) != 0 {
                return Err(ProtocolError::InvalidRankRequest("candidate reserved bits"));
            }
            let text_len = usize::from(get_u16(fixed, 16));
            let text = take_utf8(input, &mut offset, text_len, "candidate text")?.to_owned();
            candidates.push(RankCandidatePayload {
                stable_id: get_u64(fixed, 0),
                text,
                base_score: f32::from_bits(get_u32(fixed, 8)),
                base_rank: fixed[12],
                consumed_input_bytes: get_u16(fixed, 14),
            });
        }
        if offset != input.len() {
            return Err(ProtocolError::InvalidRankRequest("trailing bytes"));
        }
        let value = Self {
            context_epoch: get_u64(input, 4),
            pool_revision: get_u64(input, 12),
            deadline_ms: get_u16(input, 2),
            syllable_count: input[25],
            normalized_pinyin,
            left_context,
            candidates,
        };
        value.validate()?;
        Ok(value)
    }

    fn validate(&self) -> Result<(), ProtocolError> {
        if self.context_epoch == 0 || self.pool_revision == 0 {
            return Err(ProtocolError::InvalidRankRequest("zero identity"));
        }
        if !(1..=MAX_RANK_DEADLINE_MS).contains(&self.deadline_ms) {
            return Err(ProtocolError::InvalidRankRequest("deadline"));
        }
        let syllables = self
            .normalized_pinyin
            .split_ascii_whitespace()
            .collect::<Vec<_>>();
        if self.normalized_pinyin.len() > MAX_RANK_PINYIN_BYTES
            || syllables.is_empty()
            || syllables.len() > MAX_RANK_SYLLABLES
            || usize::from(self.syllable_count) != syllables.len()
            || syllables.join(" ") != self.normalized_pinyin
            || syllables
                .iter()
                .any(|syllable| !syllable.bytes().all(|byte| byte.is_ascii_lowercase()))
        {
            return Err(ProtocolError::InvalidRankRequest("normalized pinyin"));
        }
        if self.left_context.chars().count() > MAX_RANK_CONTEXT_CHARS
            || self.left_context.len() > MAX_RANK_CONTEXT_UTF8_BYTES
        {
            return Err(ProtocolError::InvalidRankRequest("left context"));
        }
        if self.candidates.is_empty() || self.candidates.len() > MAX_RANK_CANDIDATES {
            return Err(ProtocolError::InvalidRankRequest("candidate count"));
        }
        let mut ids = BTreeSet::new();
        let mut texts = BTreeSet::new();
        for (index, candidate) in self.candidates.iter().enumerate() {
            if candidate.stable_id == 0
                || !ids.insert(candidate.stable_id)
                || candidate.text.is_empty()
                || !texts.insert(candidate.text.as_str())
                || candidate.text.chars().count() > MAX_RANK_CANDIDATE_CHARS
                || candidate.text.len() > MAX_RANK_CANDIDATE_UTF8_BYTES
                || !candidate.base_score.is_finite()
                || usize::from(candidate.base_rank) != index
                || candidate.consumed_input_bytes == 0
                || usize::from(candidate.consumed_input_bytes)
                    > self
                        .normalized_pinyin
                        .bytes()
                        .filter(u8::is_ascii_lowercase)
                        .count()
            {
                return Err(ProtocolError::InvalidRankRequest("candidate"));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RankScorePayload {
    pub stable_id: u64,
    pub score: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RankResponsePayload {
    pub context_epoch: u64,
    pub pool_revision: u64,
    pub model_id: String,
    pub model_version: String,
    pub inference_us: u64,
    pub scores: Vec<RankScorePayload>,
}

impl RankResponsePayload {
    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        self.validate()?;
        let payload_len = RANK_RESPONSE_FIXED_BYTES
            .checked_add(self.model_id.len())
            .and_then(|value| value.checked_add(self.model_version.len()))
            .and_then(|value| value.checked_add(self.scores.len() * RANK_SCORE_BYTES))
            .ok_or(ProtocolError::PayloadTooLarge(usize::MAX))?;
        validate_payload_len(payload_len)?;
        let mut output = vec![0_u8; RANK_RESPONSE_FIXED_BYTES];
        put_u16(&mut output, 0, RANK_SCHEMA_VERSION);
        output[2] = u8::try_from(self.scores.len())
            .map_err(|_| ProtocolError::InvalidRankResponse("score count"))?;
        put_u16(
            &mut output,
            4,
            u16::try_from(self.model_id.len())
                .map_err(|_| ProtocolError::InvalidRankResponse("model id length"))?,
        );
        put_u16(
            &mut output,
            6,
            u16::try_from(self.model_version.len())
                .map_err(|_| ProtocolError::InvalidRankResponse("model version length"))?,
        );
        put_u64(&mut output, 8, self.context_epoch);
        put_u64(&mut output, 16, self.pool_revision);
        put_u64(&mut output, 24, self.inference_us);
        output.extend_from_slice(self.model_id.as_bytes());
        output.extend_from_slice(self.model_version.as_bytes());
        for score in &self.scores {
            let start = output.len();
            output.resize(start + RANK_SCORE_BYTES, 0);
            put_u64(&mut output, start, score.stable_id);
            put_u32(&mut output, start + 8, score.score.to_bits());
        }
        Ok(output)
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        if input.len() < RANK_RESPONSE_FIXED_BYTES {
            return Err(ProtocolError::InvalidRankResponse("truncated fixed header"));
        }
        if get_u16(input, 0) != RANK_SCHEMA_VERSION {
            return Err(ProtocolError::InvalidRankResponse("schema version"));
        }
        if input[3] != 0 {
            return Err(ProtocolError::InvalidRankResponse("reserved bits"));
        }
        let score_count = usize::from(input[2]);
        let model_id_len = usize::from(get_u16(input, 4));
        let model_version_len = usize::from(get_u16(input, 6));
        let mut offset = RANK_RESPONSE_FIXED_BYTES;
        let model_id = take_utf8(input, &mut offset, model_id_len, "model id")?.to_owned();
        let model_version =
            take_utf8(input, &mut offset, model_version_len, "model version")?.to_owned();
        let mut scores = Vec::with_capacity(score_count);
        for _ in 0..score_count {
            let bytes = take_bytes(input, &mut offset, RANK_SCORE_BYTES, "rank score")?;
            scores.push(RankScorePayload {
                stable_id: get_u64(bytes, 0),
                score: f32::from_bits(get_u32(bytes, 8)),
            });
        }
        if offset != input.len() {
            return Err(ProtocolError::InvalidRankResponse("trailing bytes"));
        }
        let value = Self {
            context_epoch: get_u64(input, 8),
            pool_revision: get_u64(input, 16),
            model_id,
            model_version,
            inference_us: get_u64(input, 24),
            scores,
        };
        value.validate()?;
        Ok(value)
    }

    fn validate(&self) -> Result<(), ProtocolError> {
        if self.context_epoch == 0 || self.pool_revision == 0 {
            return Err(ProtocolError::InvalidRankResponse("zero identity"));
        }
        if !valid_model_label(&self.model_id, MAX_MODEL_ID_BYTES, true)
            || !valid_model_label(&self.model_version, MAX_MODEL_VERSION_BYTES, false)
        {
            return Err(ProtocolError::InvalidRankResponse("model identity"));
        }
        if self.scores.is_empty() || self.scores.len() > MAX_RANK_CANDIDATES {
            return Err(ProtocolError::InvalidRankResponse("score count"));
        }
        let mut ids = BTreeSet::new();
        if self.scores.iter().any(|score| {
            score.stable_id == 0 || !ids.insert(score.stable_id) || !score.score.is_finite()
        }) {
            return Err(ProtocolError::InvalidRankResponse("score"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum DecodeStatus {
    Ready = 0,
    GenerationUnavailable = 1,
    NoCandidates = 2,
}

impl TryFrom<u8> for DecodeStatus {
    type Error = ProtocolError;

    fn try_from(value: u8) -> Result<Self, ProtocolError> {
        match value {
            0 => Ok(Self::Ready),
            1 => Ok(Self::GenerationUnavailable),
            2 => Ok(Self::NoCandidates),
            _ => Err(ProtocolError::InvalidDecodeResponse("status")),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum DecodeResolutionKind {
    None = 0,
    Exact = 1,
    Decoded = 2,
    Completion = 3,
}

impl TryFrom<u8> for DecodeResolutionKind {
    type Error = ProtocolError;

    fn try_from(value: u8) -> Result<Self, ProtocolError> {
        match value {
            0 => Ok(Self::None),
            1 => Ok(Self::Exact),
            2 => Ok(Self::Decoded),
            3 => Ok(Self::Completion),
            _ => Err(ProtocolError::InvalidDecodeResponse("resolution kind")),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum DecodeCorrectionKind {
    None = 0,
    KeyboardNeighbor = 1,
    MissingLetter = 2,
    FuzzyInitial = 3,
    FuzzyFinal = 4,
}

impl TryFrom<u8> for DecodeCorrectionKind {
    type Error = ProtocolError;

    fn try_from(value: u8) -> Result<Self, ProtocolError> {
        match value {
            0 => Ok(Self::None),
            1 => Ok(Self::KeyboardNeighbor),
            2 => Ok(Self::MissingLetter),
            3 => Ok(Self::FuzzyInitial),
            4 => Ok(Self::FuzzyFinal),
            _ => Err(ProtocolError::InvalidDecodeResponse("correction kind")),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodeRequestPayload {
    pub context_epoch: u64,
    pub deadline_ms: u16,
    pub max_candidates: u8,
    pub raw_pinyin: String,
    pub left_context: String,
    pub converted_prefix: String,
    /// ASCII that follows the raw pinyin inside the same composition. Empty for ordinary input;
    /// its length occupies the formerly reserved bytes 20..22, so older peers read it as empty.
    pub right_context: String,
    /// Document text right of the caret, outside the composition. Sent only to a peer that
    /// acknowledged `CAPABILITY_DOCUMENT_RIGHT_CONTEXT`; its length occupies the formerly reserved
    /// bytes 22..24, so an empty value encodes exactly as the older layout.
    pub document_right_context: String,
    pub expected_engine_generation_id: Option<[u8; 32]>,
}

pub fn is_rmb_slash_query(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() < 5
        || bytes.len() > MAX_DECODE_PINYIN_BYTES
        || !bytes[..4].eq_ignore_ascii_case(b"/rmb")
    {
        return false;
    }
    let rest = &bytes[4..];
    if let Some(dot_pos) = rest.iter().position(|b| *b == b'.') {
        let int_part = &rest[..dot_pos];
        let frac_part = &rest[dot_pos + 1..];
        (1..=12).contains(&int_part.len())
            && int_part.iter().all(u8::is_ascii_digit)
            && frac_part.len() <= 2
            && frac_part.iter().all(u8::is_ascii_digit)
    } else {
        (1..=12).contains(&rest.len()) && rest.iter().all(u8::is_ascii_digit)
    }
}

pub fn is_rmb_slash_digit_extensible(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() < 4
        || bytes.len() >= MAX_DECODE_PINYIN_BYTES
        || !bytes[..4].eq_ignore_ascii_case(b"/rmb")
    {
        return false;
    }
    let rest = &bytes[4..];
    if rest.is_empty() {
        return true;
    }
    if let Some(dot_pos) = rest.iter().position(|b| *b == b'.') {
        let int_part = &rest[..dot_pos];
        let frac_part = &rest[dot_pos + 1..];
        (1..=12).contains(&int_part.len())
            && int_part.iter().all(u8::is_ascii_digit)
            && frac_part.len() < 2
            && frac_part.iter().all(u8::is_ascii_digit)
    } else {
        rest.len() < 12 && rest.iter().all(u8::is_ascii_digit)
    }
}

pub fn is_valid_slash_query(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_DECODE_PINYIN_BYTES
        && raw.as_bytes()[0] == b'/'
        && (raw.as_bytes()[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'-')
            || is_rmb_slash_query(raw))
}

pub fn is_unicode_hex_slash_query(raw: &str) -> bool {
    if raw == "/u" || raw == "/U" {
        return true;
    }
    if !(3..=8).contains(&raw.len()) {
        return false;
    }
    let bytes = raw.as_bytes();
    if bytes[0] != b'/' {
        return false;
    }
    if bytes[1] == b'u' {
        bytes[2].is_ascii_digit() && bytes[2..].iter().all(u8::is_ascii_hexdigit)
    } else if bytes[1] == b'U' {
        bytes[2..].iter().all(u8::is_ascii_hexdigit)
    } else {
        false
    }
}

pub fn is_valid_raw_pinyin(raw: &str) -> bool {
    if is_valid_slash_query(raw) {
        return true;
    }
    !raw.is_empty()
        && raw.len() <= MAX_DECODE_PINYIN_BYTES
        && !raw.starts_with('\'')
        && !raw.contains("''")
        && raw.bytes().all(|byte| byte.is_ascii_lowercase() || byte == b'\'')
        && raw.bytes().any(|byte| byte.is_ascii_lowercase())
}

impl DecodeRequestPayload {
    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        self.validate()?;
        let payload_len = DECODE_REQUEST_FIXED_BYTES
            .checked_add(self.raw_pinyin.len())
            .and_then(|value| value.checked_add(self.left_context.len()))
            .and_then(|value| value.checked_add(self.converted_prefix.len()))
            .and_then(|value| value.checked_add(self.right_context.len()))
            .and_then(|value| value.checked_add(self.document_right_context.len()))
            .ok_or(ProtocolError::PayloadTooLarge(usize::MAX))?;
        validate_payload_len(payload_len)?;
        let mut output = vec![0_u8; DECODE_REQUEST_FIXED_BYTES];
        put_u16(&mut output, 0, DECODE_SCHEMA_VERSION);
        put_u16(&mut output, 2, self.deadline_ms);
        put_u64(&mut output, 4, self.context_epoch);
        output[12] = u8::from(self.expected_engine_generation_id.is_some());
        output[13] = self.max_candidates;
        put_u16(
            &mut output,
            14,
            u16::try_from(self.raw_pinyin.len())
                .map_err(|_| ProtocolError::InvalidDecodeRequest("pinyin length"))?,
        );
        put_u16(
            &mut output,
            16,
            u16::try_from(self.left_context.len())
                .map_err(|_| ProtocolError::InvalidDecodeRequest("context length"))?,
        );
        put_u16(
            &mut output,
            18,
            u16::try_from(self.converted_prefix.len())
                .map_err(|_| ProtocolError::InvalidDecodeRequest("prefix length"))?,
        );
        put_u16(
            &mut output,
            20,
            u16::try_from(self.right_context.len())
                .map_err(|_| ProtocolError::InvalidDecodeRequest("right context length"))?,
        );
        put_u16(
            &mut output,
            22,
            u16::try_from(self.document_right_context.len()).map_err(|_| {
                ProtocolError::InvalidDecodeRequest("document right context length")
            })?,
        );
        if let Some(generation) = self.expected_engine_generation_id {
            output[24..56].copy_from_slice(&generation);
        }
        output.extend_from_slice(self.raw_pinyin.as_bytes());
        output.extend_from_slice(self.left_context.as_bytes());
        output.extend_from_slice(self.converted_prefix.as_bytes());
        output.extend_from_slice(self.right_context.as_bytes());
        output.extend_from_slice(self.document_right_context.as_bytes());
        Ok(output)
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        if input.len() < DECODE_REQUEST_FIXED_BYTES {
            return Err(ProtocolError::InvalidDecodeRequest(
                "truncated fixed header",
            ));
        }
        if get_u16(input, 0) != DECODE_SCHEMA_VERSION {
            return Err(ProtocolError::InvalidDecodeRequest("schema version"));
        }
        if !matches!(input[12], 0 | 1) {
            return Err(ProtocolError::InvalidDecodeRequest("reserved or flags"));
        }
        let generation: [u8; 32] = input[24..56]
            .try_into()
            .expect("validated fixed-width engine generation");
        let expected_engine_generation_id = match input[12] {
            0 if generation == [0; 32] => None,
            0 => {
                return Err(ProtocolError::InvalidDecodeRequest(
                    "generation without presence flag",
                ));
            }
            _ => Some(generation),
        };
        let mut offset = DECODE_REQUEST_FIXED_BYTES;
        let raw_pinyin = take_utf8(
            input,
            &mut offset,
            usize::from(get_u16(input, 14)),
            "decode pinyin",
        )?
        .to_owned();
        let left_context = take_utf8(
            input,
            &mut offset,
            usize::from(get_u16(input, 16)),
            "decode context",
        )?
        .to_owned();
        let converted_prefix = take_utf8(
            input,
            &mut offset,
            usize::from(get_u16(input, 18)),
            "decode prefix",
        )?
        .to_owned();
        let right_context = take_utf8(
            input,
            &mut offset,
            usize::from(get_u16(input, 20)),
            "decode right context",
        )?
        .to_owned();
        let document_right_context = take_utf8(
            input,
            &mut offset,
            usize::from(get_u16(input, 22)),
            "decode document right context",
        )?
        .to_owned();
        if offset != input.len() {
            return Err(ProtocolError::InvalidDecodeRequest("trailing bytes"));
        }
        let value = Self {
            context_epoch: get_u64(input, 4),
            deadline_ms: get_u16(input, 2),
            max_candidates: input[13],
            raw_pinyin,
            left_context,
            converted_prefix,
            right_context,
            document_right_context,
            expected_engine_generation_id,
        };
        value.validate()?;
        Ok(value)
    }

    fn validate(&self) -> Result<(), ProtocolError> {
        if self.context_epoch == 0 {
            return Err(ProtocolError::InvalidDecodeRequest("zero context epoch"));
        }
        if !(1..=MAX_DECODE_DEADLINE_MS).contains(&self.deadline_ms) {
            return Err(ProtocolError::InvalidDecodeRequest("deadline"));
        }
        if !(1..=MAX_DECODE_CANDIDATES).contains(&usize::from(self.max_candidates)) {
            return Err(ProtocolError::InvalidDecodeRequest("candidate limit"));
        }
        if !is_valid_raw_pinyin(&self.raw_pinyin) {
            return Err(ProtocolError::InvalidDecodeRequest("raw pinyin"));
        }
        if self.left_context.chars().count() > MAX_DECODE_CONTEXT_CHARS
            || self.left_context.len() > MAX_DECODE_CONTEXT_UTF8_BYTES
        {
            return Err(ProtocolError::InvalidDecodeRequest("left context"));
        }
        if self.converted_prefix.chars().count() > MAX_DECODE_PREFIX_CHARS
            || self.converted_prefix.len() > MAX_DECODE_PREFIX_UTF8_BYTES
        {
            return Err(ProtocolError::InvalidDecodeRequest("converted prefix"));
        }
        if self.right_context.len() > MAX_DECODE_RIGHT_CONTEXT_BYTES
            || !self
                .right_context
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric())
        {
            return Err(ProtocolError::InvalidDecodeRequest("right context"));
        }
        if self.document_right_context.chars().count() > MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_CHARS
            || self.document_right_context.len() > MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_UTF8_BYTES
            || self.document_right_context.chars().any(char::is_control)
        {
            return Err(ProtocolError::InvalidDecodeRequest(
                "document right context",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DecodeCandidatePayload {
    pub stable_id: u64,
    pub text: String,
    pub score: f32,
    pub base_rank: u8,
    pub consumed_input_bytes: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DecodeResponsePayload {
    pub rerank_preview: Option<RerankPreviewPayload>,
    pub context_rank_ticket: u64,
    pub status: DecodeStatus,
    pub resolution: DecodeResolutionKind,
    pub correction: DecodeCorrectionKind,
    pub correction_start: u16,
    pub correction_end: u16,
    pub corrected_syllable: String,
    pub context_epoch: u64,
    pub elapsed_us: u64,
    pub engine_generation_id: [u8; 32],
    pub lexicon_schema: u16,
    pub decoder_schema: u16,
    pub consumed_input_bytes: u16,
    pub candidates: Vec<DecodeCandidatePayload>,
    pub candidate_subtitles: Vec<(u64, String)>,
}

impl DecodeResponsePayload {
    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        self.encode_for_minor(PROTOCOL_MINOR)
    }

    pub fn encode_for_minor(&self, protocol_minor: u16) -> Result<Vec<u8>, ProtocolError> {
        validate_protocol_minor(protocol_minor)?;
        self.validate_for_minor(protocol_minor)?;
        let rerank_bytes = if protocol_minor >= RERANK_PREVIEW_PROTOCOL_MINOR {
            self.rerank_preview
                .as_ref()
                .map(RerankPreviewPayload::encode)
                .transpose()?
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let candidate_bytes = self
            .candidates
            .iter()
            .try_fold(0_usize, |total, candidate| {
                total
                    .checked_add(DECODE_CANDIDATE_FIXED_BYTES + candidate.text.len())
                    .ok_or(ProtocolError::PayloadTooLarge(usize::MAX))
            })?;
        let payload_len = DECODE_RESPONSE_FIXED_BYTES
            .checked_add(self.corrected_syllable.len())
            .and_then(|value| value.checked_add(candidate_bytes))
            .and_then(|value| {
                value.checked_add(if protocol_minor >= CONTEXT_RANK_PROTOCOL_MINOR {
                    8
                } else {
                    0
                })
            })
            .ok_or(ProtocolError::PayloadTooLarge(usize::MAX))?;
        let subtitle_bytes = if protocol_minor >= CANDIDATE_SUBTITLE_PROTOCOL_MINOR {
            self.candidate_subtitles
                .iter()
                .try_fold(1_usize, |total, (_, subtitle)| {
                    total
                        .checked_add(9 + subtitle.len())
                        .ok_or(ProtocolError::PayloadTooLarge(usize::MAX))
                })?
        } else {
            0
        };
        let payload_len = payload_len
            .checked_add(if protocol_minor >= RERANK_PREVIEW_PROTOCOL_MINOR {
                4 + rerank_bytes.len()
            } else {
                0
            })
            .and_then(|value| value.checked_add(subtitle_bytes))
            .ok_or(ProtocolError::PayloadTooLarge(usize::MAX))?;
        validate_payload_len(payload_len)?;
        let mut output = vec![0_u8; DECODE_RESPONSE_FIXED_BYTES];
        put_u16(&mut output, 0, DECODE_SCHEMA_VERSION);
        output[2] = self.status as u8;
        output[3] = self.resolution as u8;
        output[4] = self.correction as u8;
        output[5] = u8::try_from(self.candidates.len())
            .map_err(|_| ProtocolError::InvalidDecodeResponse("candidate count"))?;
        put_u16(&mut output, 6, self.lexicon_schema);
        put_u16(&mut output, 8, self.decoder_schema);
        put_u16(&mut output, 10, self.consumed_input_bytes);
        put_u16(&mut output, 12, self.correction_start);
        put_u16(&mut output, 14, self.correction_end);
        put_u64(&mut output, 16, self.context_epoch);
        put_u64(&mut output, 24, self.elapsed_us);
        output[32..64].copy_from_slice(&self.engine_generation_id);
        put_u16(
            &mut output,
            64,
            u16::try_from(self.corrected_syllable.len())
                .map_err(|_| ProtocolError::InvalidDecodeResponse("corrected syllable length"))?,
        );
        output.extend_from_slice(self.corrected_syllable.as_bytes());
        for candidate in &self.candidates {
            let start = output.len();
            output.resize(start + DECODE_CANDIDATE_FIXED_BYTES, 0);
            put_u64(&mut output, start, candidate.stable_id);
            put_u32(&mut output, start + 8, candidate.score.to_bits());
            output[start + 12] = candidate.base_rank;
            put_u16(&mut output, start + 14, candidate.consumed_input_bytes);
            put_u16(
                &mut output,
                start + 16,
                u16::try_from(candidate.text.len())
                    .map_err(|_| ProtocolError::InvalidDecodeResponse("candidate text length"))?,
            );
            output.extend_from_slice(candidate.text.as_bytes());
        }
        if protocol_minor >= CONTEXT_RANK_PROTOCOL_MINOR {
            output.extend_from_slice(&self.context_rank_ticket.to_le_bytes());
        }
        if protocol_minor >= RERANK_PREVIEW_PROTOCOL_MINOR {
            output.extend_from_slice(&(rerank_bytes.len() as u32).to_le_bytes());
            output.extend_from_slice(&rerank_bytes);
        }
        if protocol_minor >= CANDIDATE_SUBTITLE_PROTOCOL_MINOR {
            let count = u8::try_from(self.candidate_subtitles.len())
                .map_err(|_| ProtocolError::InvalidDecodeResponse("candidate subtitle count"))?;
            output.push(count);
            for (stable_id, subtitle) in &self.candidate_subtitles {
                output.extend_from_slice(&stable_id.to_le_bytes());
                let len = u8::try_from(subtitle.len()).map_err(|_| {
                    ProtocolError::InvalidDecodeResponse("candidate subtitle length")
                })?;
                output.push(len);
                output.extend_from_slice(subtitle.as_bytes());
            }
        }
        Ok(output)
    }

    pub fn decode(input: &[u8]) -> Result<Self, ProtocolError> {
        Self::decode_for_minor(input, PROTOCOL_MINOR)
    }

    pub fn decode_for_minor(input: &[u8], protocol_minor: u16) -> Result<Self, ProtocolError> {
        validate_protocol_minor(protocol_minor)?;
        if input.len() < DECODE_RESPONSE_FIXED_BYTES {
            return Err(ProtocolError::InvalidDecodeResponse(
                "truncated fixed header",
            ));
        }
        if get_u16(input, 0) != DECODE_SCHEMA_VERSION {
            return Err(ProtocolError::InvalidDecodeResponse("schema version"));
        }
        if get_u16(input, 66) != 0 || get_u32(input, 68) != 0 {
            return Err(ProtocolError::InvalidDecodeResponse("reserved bits"));
        }
        let status = DecodeStatus::try_from(input[2])?;
        let resolution = DecodeResolutionKind::try_from(input[3])?;
        let correction = DecodeCorrectionKind::try_from(input[4])?;
        let candidate_count = usize::from(input[5]);
        let engine_generation_id = input[32..64]
            .try_into()
            .expect("validated fixed-width engine generation");
        let mut offset = DECODE_RESPONSE_FIXED_BYTES;
        let corrected_syllable = take_utf8(
            input,
            &mut offset,
            usize::from(get_u16(input, 64)),
            "corrected syllable",
        )?
        .to_owned();
        let mut candidates = Vec::with_capacity(candidate_count);
        for _ in 0..candidate_count {
            let fixed = take_bytes(
                input,
                &mut offset,
                DECODE_CANDIDATE_FIXED_BYTES,
                "decode candidate header",
            )?;
            if fixed[13] != 0 || get_u16(fixed, 18) != 0 {
                return Err(ProtocolError::InvalidDecodeResponse(
                    "candidate reserved bits",
                ));
            }
            let text = take_utf8(
                input,
                &mut offset,
                usize::from(get_u16(fixed, 16)),
                "decode candidate text",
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
        let context_rank_ticket = if protocol_minor >= CONTEXT_RANK_PROTOCOL_MINOR {
            let ticket = take_bytes(input, &mut offset, 8, "context ranking ticket")?;
            get_u64(ticket, 0)
        } else {
            0
        };
        let rerank_preview = if protocol_minor >= RERANK_PREVIEW_PROTOCOL_MINOR {
            let length = get_u32(
                take_bytes(input, &mut offset, 4, "rerank preview length")?,
                0,
            ) as usize;
            if length == 0 {
                None
            } else {
                Some(RerankPreviewPayload::decode(take_bytes(
                    input,
                    &mut offset,
                    length,
                    "rerank preview",
                )?)?)
            }
        } else {
            None
        };
        let candidate_subtitles = if protocol_minor >= CANDIDATE_SUBTITLE_PROTOCOL_MINOR {
            let count_byte = take_bytes(input, &mut offset, 1, "candidate subtitles count")?[0];
            let sub_count = usize::from(count_byte);
            if sub_count > MAX_DECODE_CANDIDATES {
                return Err(ProtocolError::InvalidDecodeResponse(
                    "candidate subtitles count",
                ));
            }
            let mut entries = Vec::with_capacity(sub_count);
            for _ in 0..sub_count {
                let header =
                    take_bytes(input, &mut offset, 9, "candidate subtitle header")?;
                let stable_id = get_u64(header, 0);
                let sub_len = usize::from(header[8]);
                let subtitle = take_utf8(input, &mut offset, sub_len, "candidate subtitle text")?
                    .to_owned();
                entries.push((stable_id, subtitle));
            }
            entries
        } else {
            Vec::new()
        };
        if offset != input.len() {
            return Err(ProtocolError::InvalidDecodeResponse("trailing bytes"));
        }
        let value = Self {
            context_rank_ticket,
            rerank_preview,
            status,
            resolution,
            correction,
            correction_start: get_u16(input, 12),
            correction_end: get_u16(input, 14),
            corrected_syllable,
            context_epoch: get_u64(input, 16),
            elapsed_us: get_u64(input, 24),
            engine_generation_id,
            lexicon_schema: get_u16(input, 6),
            decoder_schema: get_u16(input, 8),
            consumed_input_bytes: get_u16(input, 10),
            candidates,
            candidate_subtitles,
        };
        value.validate_for_minor(protocol_minor)?;
        Ok(value)
    }

    fn validate_for_minor(&self, protocol_minor: u16) -> Result<(), ProtocolError> {
        if protocol_minor >= RERANK_PREVIEW_PROTOCOL_MINOR
            && let Some(preview) = &self.rerank_preview
        {
            preview.validate()?;
            if self.status != DecodeStatus::Ready
                || preview
                    .candidates
                    .iter()
                    .zip(&preview.primary_ranks)
                    .any(|(candidate, rank)| {
                        *rank > 0
                            && self
                                .candidates
                                .get(usize::from(*rank) - 1)
                                .is_none_or(|primary| primary.stable_id != candidate.stable_id)
                    })
            {
                return Err(ProtocolError::InvalidDecodeResponse(
                    "rerank primary mapping",
                ));
            }
        }
        if self.context_epoch == 0
            || self.lexicon_schema != LEXICON_SCHEMA_VERSION
            || self.decoder_schema != DECODER_SCHEMA_VERSION
        {
            return Err(ProtocolError::InvalidDecodeResponse("identity or schema"));
        }
        let correction_valid = match self.correction {
            DecodeCorrectionKind::None => {
                self.correction_start == 0
                    && self.correction_end == 0
                    && self.corrected_syllable.is_empty()
            }
            _ => {
                self.correction_start < self.correction_end
                    && usize::from(self.correction_end) <= MAX_DECODE_PINYIN_BYTES
                    && !self.corrected_syllable.is_empty()
                    && self.corrected_syllable.len() <= MAX_DECODE_CORRECTED_SYLLABLE_BYTES
                    && self
                        .corrected_syllable
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase())
            }
        };
        if !correction_valid {
            return Err(ProtocolError::InvalidDecodeResponse("correction"));
        }
        match self.status {
            DecodeStatus::Ready
                if self.resolution == DecodeResolutionKind::None
                    || self.consumed_input_bytes == 0
                    || usize::from(self.consumed_input_bytes) > MAX_DECODE_PINYIN_BYTES
                    || self.candidates.is_empty()
                    || self.candidates.len() > MAX_DECODE_CANDIDATES =>
            {
                return Err(ProtocolError::InvalidDecodeResponse("ready result"));
            }
            DecodeStatus::GenerationUnavailable
                if self.resolution != DecodeResolutionKind::None
                    || self.correction != DecodeCorrectionKind::None
                    || self.consumed_input_bytes != 0
                    || !self.candidates.is_empty() =>
            {
                return Err(ProtocolError::InvalidDecodeResponse(
                    "generation unavailable result",
                ));
            }
            DecodeStatus::NoCandidates
                if self.resolution != DecodeResolutionKind::None
                    || self.correction != DecodeCorrectionKind::None
                    || self.consumed_input_bytes != 0
                    || !self.candidates.is_empty() =>
            {
                return Err(ProtocolError::InvalidDecodeResponse("no candidates result"));
            }
            _ => {}
        }
        let mut ids = BTreeSet::new();
        let mut texts = BTreeSet::new();
        for (index, candidate) in self.candidates.iter().enumerate() {
            if candidate.stable_id == 0
                || !ids.insert(candidate.stable_id)
                || candidate.text.is_empty()
                || !texts.insert(candidate.text.as_str())
                || candidate.text.chars().count() > MAX_DECODE_CANDIDATE_CHARS
                || candidate.text.len() > MAX_DECODE_CANDIDATE_UTF8_BYTES
                || !candidate.score.is_finite()
                || usize::from(candidate.base_rank) != index
                || candidate.consumed_input_bytes == 0
                || candidate.consumed_input_bytes > self.consumed_input_bytes
                || (protocol_minor < PARTIAL_DECODE_CANDIDATES_PROTOCOL_MINOR
                    && candidate.consumed_input_bytes != self.consumed_input_bytes)
            {
                return Err(ProtocolError::InvalidDecodeResponse("candidate"));
            }
        }
        if protocol_minor >= CANDIDATE_SUBTITLE_PROTOCOL_MINOR {
            if self.candidate_subtitles.len() > MAX_DECODE_CANDIDATES {
                return Err(ProtocolError::InvalidDecodeResponse(
                    "candidate subtitles count",
                ));
            }
            if self.status != DecodeStatus::Ready && !self.candidate_subtitles.is_empty() {
                return Err(ProtocolError::InvalidDecodeResponse(
                    "candidate subtitles non-ready",
                ));
            }
            let mut seen_sub_ids = BTreeSet::new();
            for (stable_id, subtitle) in &self.candidate_subtitles {
                if *stable_id == 0
                    || !seen_sub_ids.insert(*stable_id)
                    || subtitle.is_empty()
                    || subtitle.len() > MAX_CANDIDATE_SUBTITLE_UTF8_BYTES
                    || subtitle.chars().any(char::is_control)
                {
                    return Err(ProtocolError::InvalidDecodeResponse("candidate subtitle"));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestSequence {
    session_nonce: u64,
    protocol_minor: u16,
    last_request_id: u64,
}

impl RequestSequence {
    pub fn new(session_nonce: u64) -> Result<Self, ProtocolError> {
        Self::new_with_minor(session_nonce, PROTOCOL_MINOR)
    }

    pub fn new_with_minor(session_nonce: u64, protocol_minor: u16) -> Result<Self, ProtocolError> {
        if session_nonce == 0 {
            return Err(ProtocolError::ZeroSessionNonce);
        }
        validate_protocol_minor(protocol_minor)?;
        Ok(Self {
            session_nonce,
            protocol_minor,
            last_request_id: 0,
        })
    }

    pub fn accept(&mut self, header: &FrameHeader) -> Result<(), ProtocolError> {
        if header.protocol_minor != self.protocol_minor {
            return Err(ProtocolError::ProtocolMinorMismatch {
                expected: self.protocol_minor,
                received: header.protocol_minor,
            });
        }
        if header.session_nonce != self.session_nonce {
            return Err(ProtocolError::SessionNonceMismatch);
        }
        if header.request_id == 0 {
            return Err(ProtocolError::ZeroRequestId);
        }
        if header.request_id <= self.last_request_id {
            return Err(ProtocolError::ReplayedRequest {
                previous: self.last_request_id,
                received: header.request_id,
            });
        }
        self.last_request_id = header.request_id;
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProtocolError {
    BadMagic,
    TruncatedHeader(usize),
    TruncatedFrame(usize),
    IncompatibleMajor(u16),
    UnsupportedMinor(u16),
    ProtocolMinorMismatch {
        expected: u16,
        received: u16,
    },
    UnknownMessageKind(u16),
    UnknownFlags(u16),
    PayloadTooLarge(usize),
    BufferLimitExceeded(usize),
    PayloadLengthMismatch {
        declared: u32,
        actual: usize,
    },
    InvalidPayloadLength {
        kind: MessageKind,
        expected: usize,
        actual: usize,
    },
    InvalidHelloLimit(u32),
    InvalidHelloAck,
    ZeroSessionNonce,
    SessionNonceMismatch,
    ZeroRequestId,
    ReplayedRequest {
        previous: u64,
        received: u64,
    },
    InvalidRankRequest(&'static str),
    InvalidRankResponse(&'static str),
    InvalidDecodeRequest(&'static str),
    InvalidDecodeResponse(&'static str),
    InvalidCandidateFeedback(&'static str),
    InvalidInputConfig(&'static str),
    InvalidFrontendStatus(&'static str),
    InvalidContextSnapshot(&'static str),
    InvalidCandidateUi(&'static str),
    TruncatedTypedPayload(&'static str),
    InvalidUtf8(&'static str),
}

impl Display for ProtocolError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl Error for ProtocolError {}

fn validate_payload_len(payload_len: usize) -> Result<(), ProtocolError> {
    if payload_len > MAX_PAYLOAD_BYTES {
        Err(ProtocolError::PayloadTooLarge(payload_len))
    } else {
        Ok(())
    }
}

fn validate_protocol_minor(protocol_minor: u16) -> Result<(), ProtocolError> {
    if !(MIN_COMPATIBLE_PROTOCOL_MINOR..=PROTOCOL_MINOR).contains(&protocol_minor) {
        Err(ProtocolError::UnsupportedMinor(protocol_minor))
    } else {
        Ok(())
    }
}

fn get_u16(input: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(
        input[offset..offset + 2]
            .try_into()
            .expect("caller validates header or payload width"),
    )
}

fn take_bytes<'a>(
    input: &'a [u8],
    offset: &mut usize,
    length: usize,
    label: &'static str,
) -> Result<&'a [u8], ProtocolError> {
    let end = offset
        .checked_add(length)
        .ok_or(ProtocolError::PayloadTooLarge(usize::MAX))?;
    let value = input
        .get(*offset..end)
        .ok_or(ProtocolError::TruncatedTypedPayload(label))?;
    *offset = end;
    Ok(value)
}

fn take_utf8<'a>(
    input: &'a [u8],
    offset: &mut usize,
    length: usize,
    label: &'static str,
) -> Result<&'a str, ProtocolError> {
    std::str::from_utf8(take_bytes(input, offset, length, label)?)
        .map_err(|_| ProtocolError::InvalidUtf8(label))
}

fn valid_model_label(value: &str, maximum: usize, slash: bool) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'.' | b'_' | b'-')
                || (slash && byte == b'/')
        })
}

fn get_u32(input: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(
        input[offset..offset + 4]
            .try_into()
            .expect("caller validates header or payload width"),
    )
}

fn get_u64(input: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(
        input[offset..offset + 8]
            .try_into()
            .expect("caller validates header or payload width"),
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    fn health_frame(request_id: u64) -> Frame {
        Frame::new(
            MessageKind::Health,
            Health {
                client_ticks: request_id * 10,
            }
            .encode()
            .to_vec(),
            7,
            request_id,
            11,
            13,
        )
        .expect("valid health frame")
    }

    #[test]
    fn header_and_typed_payload_round_trip() {
        let hello = Hello {
            max_frame_bytes: MAX_FRAME_BYTES as u32,
            capabilities: 3,
            process_id: 42,
            session_id: 9,
            build_id: *b"0123456789ABCDEF",
        };
        let frame = Frame::new(
            MessageKind::Hello,
            hello.encode().expect("valid hello").to_vec(),
            0,
            0,
            0,
            0,
        )
        .expect("valid frame");
        let encoded = frame.encode().expect("encodes");
        let header = FrameHeader::decode(&encoded[..HEADER_BYTES]).expect("header decodes");
        assert_eq!(header, frame.header);
        assert_eq!(
            Hello::decode(&encoded[HEADER_BYTES..]).expect("hello decodes"),
            hello
        );
    }

    #[test]
    fn current_codec_preserves_previous_minor_frames_for_rolling_updates() {
        let frame = Frame::new_with_minor(
            MIN_COMPATIBLE_PROTOCOL_MINOR,
            MessageKind::Health,
            Health { client_ticks: 7 }.encode().to_vec(),
            11,
            13,
            0,
            0,
        )
        .expect("previous minor frame");
        let encoded = frame.encode().expect("previous minor encodes");
        let decoded = FrameHeader::decode(&encoded[..HEADER_BYTES]).expect("header decodes");
        assert_eq!(decoded.protocol_minor, MIN_COMPATIBLE_PROTOCOL_MINOR);
        assert_eq!(decoded, frame.header);

        let ack = HelloAck {
            status: 0,
            selected_minor: MIN_COMPATIBLE_PROTOCOL_MINOR,
            max_frame_bytes: MAX_FRAME_BYTES as u32,
            capabilities: CAPABILITY_HEALTH,
            session_nonce: 17,
            process_id: 19,
            session_id: 23,
            build_id: *b"PREVIOUS-MINOR00",
            engine_generation_id: None,
        };
        assert_eq!(
            HelloAck::decode_for_minor(
                &ack.encode_for_minor(MIN_COMPATIBLE_PROTOCOL_MINOR)
                    .expect("ack encodes"),
                MIN_COMPATIBLE_PROTOCOL_MINOR,
            )
            .expect("ack decodes"),
            ack
        );
    }

    #[test]
    fn decoder_accepts_every_fragment_boundary_and_coalesced_frames() {
        let first = health_frame(1).encode().expect("first");
        let second = health_frame(2).encode().expect("second");
        let mut stream = first.clone();
        stream.extend_from_slice(&second);

        for split in 0..=stream.len() {
            let mut decoder = FrameDecoder::default();
            let mut frames = decoder.push(&stream[..split]).expect("prefix");
            frames.extend(decoder.push(&stream[split..]).expect("suffix"));
            decoder.finish().expect("complete stream");
            assert_eq!(frames, vec![health_frame(1), health_frame(2)]);
        }

        let mut byte_decoder = FrameDecoder::default();
        let mut frames = Vec::new();
        for byte in stream {
            frames.extend(byte_decoder.push(&[byte]).expect("single byte"));
        }
        assert_eq!(frames, vec![health_frame(1), health_frame(2)]);
        byte_decoder.finish().expect("complete byte stream");
    }

    #[test]
    fn decoder_rejects_invalid_header_before_payload_allocation() {
        let mut header = health_frame(1).header.encode().expect("header");
        put_u32(&mut header, 12, (MAX_PAYLOAD_BYTES as u32) + 1);
        assert!(matches!(
            FrameDecoder::default().push(&header),
            Err(ProtocolError::PayloadTooLarge(_))
        ));

        let mut bad_magic = header;
        bad_magic[0] = b'X';
        assert_eq!(
            FrameDecoder::default().push(&bad_magic),
            Err(ProtocolError::BadMagic)
        );
    }

    #[test]
    fn decoder_rejects_unknown_version_kind_flags_and_unfinished_data() {
        let valid = health_frame(1).header.encode().expect("header");
        for (offset, value, expected) in [
            (
                4,
                PROTOCOL_MAJOR + 1,
                ProtocolError::IncompatibleMajor(PROTOCOL_MAJOR + 1),
            ),
            (
                6,
                PROTOCOL_MINOR + 1,
                ProtocolError::UnsupportedMinor(PROTOCOL_MINOR + 1),
            ),
            (8, 999, ProtocolError::UnknownMessageKind(999)),
            (10, 1, ProtocolError::UnknownFlags(1)),
        ] {
            let mut bytes = valid;
            put_u16(&mut bytes, offset, value);
            assert_eq!(FrameDecoder::default().push(&bytes), Err(expected));
        }

        let mut decoder = FrameDecoder::default();
        decoder.push(&valid[..20]).expect("partial header");
        assert_eq!(decoder.finish(), Err(ProtocolError::TruncatedFrame(20)));
    }

    #[test]
    fn decoder_buffer_is_hard_bounded() {
        let oversized = vec![0_u8; MAX_BUFFERED_BYTES + 1];
        let mut decoder = FrameDecoder::default();
        assert_eq!(
            decoder.push(&oversized),
            Err(ProtocolError::BufferLimitExceeded(oversized.len()))
        );
        assert_eq!(decoder.buffered_len(), 0);
    }

    #[test]
    fn request_sequence_rejects_wrong_nonce_zero_and_replay() {
        assert_eq!(
            RequestSequence::new(0),
            Err(ProtocolError::ZeroSessionNonce)
        );
        let mut sequence = RequestSequence::new(7).expect("nonce");
        sequence.accept(&health_frame(1).header).expect("first");
        assert_eq!(
            sequence.accept(&health_frame(1).header),
            Err(ProtocolError::ReplayedRequest {
                previous: 1,
                received: 1
            })
        );
        let mut wrong_nonce = health_frame(2).header;
        wrong_nonce.session_nonce = 8;
        assert_eq!(
            sequence.accept(&wrong_nonce),
            Err(ProtocolError::SessionNonceMismatch)
        );
        let mut zero = health_frame(2).header;
        zero.request_id = 0;
        assert_eq!(sequence.accept(&zero), Err(ProtocolError::ZeroRequestId));

        let mut previous_minor = health_frame(2).header;
        previous_minor.protocol_minor = MIN_COMPATIBLE_PROTOCOL_MINOR;
        assert_eq!(
            sequence.accept(&previous_minor),
            Err(ProtocolError::ProtocolMinorMismatch {
                expected: PROTOCOL_MINOR,
                received: MIN_COMPATIBLE_PROTOCOL_MINOR,
            })
        );
    }

    #[test]
    fn typed_payloads_reject_wrong_lengths_and_limits() {
        assert!(matches!(
            Hello::decode(&[0; 4]),
            Err(ProtocolError::InvalidPayloadLength { .. })
        ));
        let invalid = Hello {
            max_frame_bytes: 1,
            capabilities: 0,
            process_id: 0,
            session_id: 0,
            build_id: [0; 16],
        };
        assert_eq!(invalid.encode(), Err(ProtocolError::InvalidHelloLimit(1)));
        assert!(matches!(
            Health::decode(&[]),
            Err(ProtocolError::InvalidPayloadLength { .. })
        ));
        let ack = HelloAck {
            status: 0,
            selected_minor: PROTOCOL_MINOR,
            max_frame_bytes: MAX_FRAME_BYTES as u32,
            capabilities: 3,
            session_nonce: 7,
            process_id: 9,
            session_id: 11,
            build_id: *b"FEDCBA9876543210",
            engine_generation_id: Some([0xAB; 32]),
        };
        assert_eq!(
            HelloAck::decode(&ack.encode().expect("ack")).expect("decodes"),
            ack
        );
    }

    fn rank_request() -> RankRequestPayload {
        RankRequestPayload {
            context_epoch: 2,
            pool_revision: 3,
            deadline_ms: 45,
            syllable_count: 2,
            normalized_pinyin: "xian jin".to_owned(),
            left_context: "这个系统使用".to_owned(),
            candidates: vec![
                RankCandidatePayload {
                    stable_id: 11,
                    text: "现金".to_owned(),
                    base_score: 300.0,
                    base_rank: 0,
                    consumed_input_bytes: 7,
                },
                RankCandidatePayload {
                    stable_id: 12,
                    text: "先进".to_owned(),
                    base_score: 200.0,
                    base_rank: 1,
                    consumed_input_bytes: 7,
                },
            ],
        }
    }

    #[test]
    fn rank_request_and_response_round_trip_inside_bounded_frames() {
        let request = rank_request();
        let payload = request.encode().expect("request encodes");
        assert_eq!(
            RankRequestPayload::decode(&payload).expect("request decodes"),
            request
        );
        let frame =
            Frame::new(MessageKind::RankRequest, payload, 7, 9, 10, 11).expect("request frame");
        assert!(frame.encode().expect("frame encodes").len() <= MAX_FRAME_BYTES);

        let response = RankResponsePayload {
            context_epoch: 2,
            pool_revision: 3,
            model_id: "cnime/transformer-int8".to_owned(),
            model_version: "0.1.0".to_owned(),
            inference_us: 500,
            scores: vec![
                RankScorePayload {
                    stable_id: 11,
                    score: -1.25,
                },
                RankScorePayload {
                    stable_id: 12,
                    score: 2.5,
                },
            ],
        };
        let payload = response.encode().expect("response encodes");
        assert_eq!(
            RankResponsePayload::decode(&payload).expect("response decodes"),
            response
        );
    }

    fn decode_request() -> DecodeRequestPayload {
        DecodeRequestPayload {
            context_epoch: 2,
            deadline_ms: 45,
            max_candidates: 8,
            raw_pinyin: "nihao".to_owned(),
            left_context: "欢迎使用".to_owned(),
            converted_prefix: "码农".to_owned(),
            right_context: String::new(),
            document_right_context: String::new(),
            expected_engine_generation_id: Some([0xAB; 32]),
        }
    }

    #[test]
    fn decode_request_right_context_round_trips_and_old_layout_reads_as_empty() {
        let mut request = decode_request();
        let legacy = request
            .encode()
            .expect("request without right context encodes");
        assert_eq!(
            get_u32(&legacy, 20),
            0,
            "old peers see the reserved word unchanged"
        );

        request.raw_pinyin = "jishi".to_owned();
        request.right_context = "GB".to_owned();
        let payload = request
            .encode()
            .expect("request with right context encodes");
        assert_eq!(
            DecodeRequestPayload::decode(&payload).expect("request decodes"),
            request
        );

        for invalid in ["G B", "，", &"A".repeat(MAX_DECODE_RIGHT_CONTEXT_BYTES + 1)] {
            request.right_context = invalid.to_owned();
            assert!(request.encode().is_err(), "{invalid:?}");
        }
        let mut reserved = legacy;
        reserved[22] = 1;
        assert!(
            DecodeRequestPayload::decode(&reserved).is_err(),
            "a document right context length without its bytes is rejected"
        );
    }

    #[test]
    fn decode_request_document_right_context_round_trips_and_empty_keeps_the_old_layout() {
        let mut request = decode_request();
        let legacy = request.encode().expect("request encodes");
        assert_eq!(get_u16(&legacy, 22), 0, "empty keeps the reserved bytes");

        request.raw_pinyin = "jiekou".to_owned();
        request.document_right_context = "文档，稍后".to_owned();
        let payload = request.encode().expect("request encodes");
        assert_eq!(payload.len(), legacy.len() + 1 + "文档，稍后".len());
        assert_eq!(
            DecodeRequestPayload::decode(&payload).expect("request decodes"),
            request
        );

        for invalid in [
            "文\n档".to_owned(),
            "文".repeat(MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_CHARS + 1),
        ] {
            request.document_right_context = invalid.clone();
            assert!(request.encode().is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn decode_request_and_response_round_trip_with_generation_identity() {
        let request = decode_request();
        let payload = request.encode().expect("decode request encodes");
        assert_eq!(
            DecodeRequestPayload::decode(&payload).expect("decode request decodes"),
            request
        );
        let frame = Frame::new(MessageKind::DecodeRequest, payload, 7, 9, 10, 11)
            .expect("decode request frame");
        assert!(frame.encode().expect("frame encodes").len() <= MAX_FRAME_BYTES);

        let response = DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: DecodeStatus::Ready,
            resolution: DecodeResolutionKind::Decoded,
            correction: DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: 2,
            elapsed_us: 500,
            engine_generation_id: [0xAB; 32],
            lexicon_schema: LEXICON_SCHEMA_VERSION,
            decoder_schema: DECODER_SCHEMA_VERSION,
            consumed_input_bytes: 5,
            candidates: vec![
                DecodeCandidatePayload {
                    stable_id: 11,
                    text: "你好".to_owned(),
                    score: 300.0,
                    base_rank: 0,
                    consumed_input_bytes: 5,
                },
                DecodeCandidatePayload {
                    stable_id: 12,
                    text: "拟好".to_owned(),
                    score: 200.0,
                    base_rank: 1,
                    consumed_input_bytes: 5,
                },
            ],
            candidate_subtitles: Vec::new(),
        };
        let payload = response.encode().expect("decode response encodes");
        assert_eq!(
            DecodeResponsePayload::decode(&payload).expect("decode response decodes"),
            response
        );
    }

    #[test]
    fn decode_response_carries_sparse_subtitles_at_minor_13_and_preserves_minor_12() {
        let mut response = DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: DecodeStatus::Ready,
            resolution: DecodeResolutionKind::Decoded,
            correction: DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: 2,
            elapsed_us: 500,
            engine_generation_id: [0xAB; 32],
            lexicon_schema: LEXICON_SCHEMA_VERSION,
            decoder_schema: DECODER_SCHEMA_VERSION,
            consumed_input_bytes: 12,
            candidates: vec![
                DecodeCandidatePayload {
                    stable_id: 11,
                    text: "落霞与孤鹜齐飞".to_owned(),
                    score: 300.0,
                    base_rank: 0,
                    consumed_input_bytes: 12,
                },
                DecodeCandidatePayload {
                    stable_id: 12,
                    text: "其他候选".to_owned(),
                    score: 200.0,
                    base_rank: 1,
                    consumed_input_bytes: 12,
                },
            ],
            candidate_subtitles: vec![(11, "王勃·滕王阁序".to_owned())],
        };
        let encoded_13 = response.encode_for_minor(13).expect("minor 13 encodes");
        assert_eq!(
            DecodeResponsePayload::decode_for_minor(&encoded_13, 13).expect("minor 13 decodes"),
            response
        );
        let encoded_12 = response.encode_for_minor(12).expect("minor 12 encodes");
        let decoded_12 =
            DecodeResponsePayload::decode_for_minor(&encoded_12, 12).expect("minor 12 decodes");
        assert!(decoded_12.candidate_subtitles.is_empty());

        response.candidate_subtitles = vec![(11, String::new())];
        assert!(response.encode_for_minor(13).is_err());
        response.candidate_subtitles = vec![(11, "dup1".to_owned()), (11, "dup2".to_owned())];
        assert!(response.encode_for_minor(13).is_err());
    }

    #[test]
    fn protocol_minor_two_carries_partial_decode_candidates_without_breaking_minor_one() {
        let response = DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: DecodeStatus::Ready,
            resolution: DecodeResolutionKind::Exact,
            correction: DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: 2,
            elapsed_us: 500,
            engine_generation_id: [0xAB; 32],
            lexicon_schema: LEXICON_SCHEMA_VERSION,
            decoder_schema: DECODER_SCHEMA_VERSION,
            consumed_input_bytes: 9,
            candidates: vec![
                DecodeCandidatePayload {
                    stable_id: 11,
                    text: "接下来".to_owned(),
                    score: 300.0,
                    base_rank: 0,
                    consumed_input_bytes: 9,
                },
                DecodeCandidatePayload {
                    stable_id: 12,
                    text: "接".to_owned(),
                    score: 200.0,
                    base_rank: 1,
                    consumed_input_bytes: 3,
                },
            ],
            candidate_subtitles: Vec::new(),
        };

        let payload = response
            .encode_for_minor(PARTIAL_DECODE_CANDIDATES_PROTOCOL_MINOR)
            .expect("minor two carries partial candidates");
        assert_eq!(
            DecodeResponsePayload::decode_for_minor(
                &payload,
                PARTIAL_DECODE_CANDIDATES_PROTOCOL_MINOR
            )
            .expect("minor two decodes partial candidates"),
            response
        );
        assert_eq!(
            response.encode_for_minor(1),
            Err(ProtocolError::InvalidDecodeResponse("candidate"))
        );
        assert_eq!(
            DecodeResponsePayload::decode_for_minor(&payload, 1),
            Err(ProtocolError::InvalidDecodeResponse("candidate"))
        );
    }

    #[test]
    fn decode_generation_unavailable_is_explicit_and_candidate_free() {
        let response = DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: DecodeStatus::GenerationUnavailable,
            resolution: DecodeResolutionKind::None,
            correction: DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: 2,
            elapsed_us: 7,
            engine_generation_id: [0xCD; 32],
            lexicon_schema: LEXICON_SCHEMA_VERSION,
            decoder_schema: DECODER_SCHEMA_VERSION,
            consumed_input_bytes: 0,
            candidates: Vec::new(),
            candidate_subtitles: Vec::new(),
        };
        let payload = response.encode().expect("unavailable response encodes");
        assert_eq!(
            DecodeResponsePayload::decode(&payload).expect("unavailable response decodes"),
            response
        );

        let no_candidates = DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: DecodeStatus::NoCandidates,
            ..response.clone()
        };
        let payload = no_candidates
            .encode()
            .expect("no-candidates response encodes");
        assert_eq!(
            DecodeResponsePayload::decode(&payload).expect("no-candidates response decodes"),
            no_candidates
        );

        let mut invalid = response;
        invalid.candidates.push(DecodeCandidatePayload {
            stable_id: 1,
            text: "你".to_owned(),
            score: 1.0,
            base_rank: 0,
            consumed_input_bytes: 1,
        });
        assert_eq!(
            invalid.encode(),
            Err(ProtocolError::InvalidDecodeResponse(
                "generation unavailable result"
            ))
        );
    }

    #[test]
    fn decode_payloads_reject_unbounded_and_ambiguous_values() {
        let mut request = decode_request();
        request.raw_pinyin.push('1');
        assert_eq!(
            request.encode(),
            Err(ProtocolError::InvalidDecodeRequest("raw pinyin"))
        );

        for bad in ["'xian", "xian''gai"] {
            let mut invalid_sep = decode_request();
            invalid_sep.raw_pinyin = bad.to_owned();
            assert_eq!(
                invalid_sep.encode(),
                Err(ProtocolError::InvalidDecodeRequest("raw pinyin"))
            );
        }
        for good in [
            "xian'",
            "xian'gaizhege",
            "xi'an",
            "/",
            "/alpha",
            "/Omega",
            "/R",
            "/x2",
            "/u221a",
            "/a_b-1",
        ] {
            let mut valid_sep = decode_request();
            valid_sep.raw_pinyin = good.to_owned();
            let wire = valid_sep.encode().expect("valid raw_pinyin encodes");
            assert_eq!(DecodeRequestPayload::decode(&wire).unwrap(), valid_sep);
        }
        let mut too_long_slash = decode_request();
        too_long_slash.raw_pinyin = format!("/{}", "a".repeat(MAX_DECODE_PINYIN_BYTES));
        assert_eq!(
            too_long_slash.encode(),
            Err(ProtocolError::InvalidDecodeRequest("raw pinyin"))
        );

        let mut encoded = decode_request().encode().expect("valid request");
        encoded[12] = 0;
        assert_eq!(
            DecodeRequestPayload::decode(&encoded),
            Err(ProtocolError::InvalidDecodeRequest(
                "generation without presence flag"
            ))
        );
    }

    #[test]
    fn rank_request_rejects_nonfinite_duplicate_unbounded_and_malformed_values() {
        let mut invalid = rank_request();
        invalid.candidates[0].base_score = f32::NAN;
        assert_eq!(
            invalid.encode(),
            Err(ProtocolError::InvalidRankRequest("candidate"))
        );

        let mut duplicate = rank_request();
        duplicate.candidates[1].stable_id = duplicate.candidates[0].stable_id;
        assert_eq!(
            duplicate.encode(),
            Err(ProtocolError::InvalidRankRequest("candidate"))
        );

        let mut duplicate_text = rank_request();
        duplicate_text.candidates[1].text = duplicate_text.candidates[0].text.clone();
        assert_eq!(
            duplicate_text.encode(),
            Err(ProtocolError::InvalidRankRequest("candidate"))
        );

        let mut context = rank_request();
        context.left_context = "测".repeat(MAX_RANK_CONTEXT_CHARS + 1);
        assert_eq!(
            context.encode(),
            Err(ProtocolError::InvalidRankRequest("left context"))
        );

        let mut encoded = rank_request().encode().expect("valid request");
        encoded.pop();
        assert!(matches!(
            RankRequestPayload::decode(&encoded),
            Err(ProtocolError::TruncatedTypedPayload(_))
        ));

        let mut invalid_utf8 = rank_request().encode().expect("valid request");
        invalid_utf8[RANK_REQUEST_FIXED_BYTES] = 0xFF;
        assert_eq!(
            RankRequestPayload::decode(&invalid_utf8),
            Err(ProtocolError::InvalidUtf8("pinyin"))
        );

        let mut reserved = rank_request().encode().expect("valid request");
        put_u16(&mut reserved, 26, 1);
        assert_eq!(
            RankRequestPayload::decode(&reserved),
            Err(ProtocolError::InvalidRankRequest("reserved bits"))
        );
    }

    #[test]
    fn rank_request_accepts_9_to_12_char_candidates_and_rejects_13_chars() {
        assert_eq!(LEGACY_MAX_RANK_CANDIDATE_CHARS, 8);
        assert_eq!(MAX_RANK_CANDIDATE_CHARS, 12);
        assert_eq!(MAX_RANK_CANDIDATE_UTF8_BYTES, 48);

        let normalized_pinyin = "wo men yi qi lai ce shi jiu dao shi er zi".to_owned();
        let letter_count = normalized_pinyin
            .bytes()
            .filter(u8::is_ascii_lowercase)
            .count() as u16;
        assert_eq!(normalized_pinyin.split_ascii_whitespace().count(), 12);

        let valid_9_to_12 = RankRequestPayload {
            context_epoch: 5,
            pool_revision: 9,
            deadline_ms: 45,
            syllable_count: 12,
            normalized_pinyin: normalized_pinyin.clone(),
            left_context: "测试长句".to_owned(),
            candidates: vec![
                RankCandidatePayload {
                    stable_id: 101,
                    text: "我们一起来测试九字".to_owned(), // 9 chars
                    base_score: -4.0,
                    base_rank: 0,
                    consumed_input_bytes: letter_count - 4,
                },
                RankCandidatePayload {
                    stable_id: 102,
                    text: "我们一起来测试十字词".to_owned(), // 10 chars
                    base_score: -3.5,
                    base_rank: 1,
                    consumed_input_bytes: letter_count - 2,
                },
                RankCandidatePayload {
                    stable_id: 103,
                    text: "我们一起来测试十一字词".to_owned(), // 11 chars
                    base_score: -3.0,
                    base_rank: 2,
                    consumed_input_bytes: letter_count - 1,
                },
                RankCandidatePayload {
                    stable_id: 104,
                    text: "我们一起来测试九到十二字".to_owned(), // 12 chars (36 UTF-8 bytes)
                    base_score: -2.0,
                    base_rank: 3,
                    consumed_input_bytes: letter_count,
                },
                RankCandidatePayload {
                    stable_id: 105,
                    text: "😀".repeat(MAX_RANK_CANDIDATE_CHARS), // 12 chars (48 UTF-8 bytes)
                    base_score: -5.0,
                    base_rank: 4,
                    consumed_input_bytes: letter_count,
                },
            ],
        };
        assert_eq!(valid_9_to_12.candidates[0].text.chars().count(), 9);
        assert_eq!(valid_9_to_12.candidates[1].text.chars().count(), 10);
        assert_eq!(valid_9_to_12.candidates[2].text.chars().count(), 11);
        assert_eq!(valid_9_to_12.candidates[3].text.chars().count(), 12);
        assert_eq!(valid_9_to_12.candidates[4].text.chars().count(), 12);
        assert_eq!(
            valid_9_to_12.candidates[4].text.len(),
            MAX_RANK_CANDIDATE_UTF8_BYTES
        );

        let encoded = valid_9_to_12
            .encode()
            .expect("9..=12 char candidates must encode");
        assert_eq!(
            RankRequestPayload::decode(&encoded).expect("9..=12 char candidates must decode"),
            valid_9_to_12
        );
        let frame = Frame::new(MessageKind::RankRequest, encoded, 7, 1, 5, 9).expect("frame");
        assert!(frame.encode().expect("frame encodes").len() <= MAX_FRAME_BYTES);

        // 13-char candidate must be rejected on encode even when UTF-8 byte length <= 48.
        let overlong_text = "一二三四五六七八九十甲乙丙".to_owned();
        assert_eq!(overlong_text.chars().count(), 13);
        assert!(overlong_text.len() <= MAX_RANK_CANDIDATE_UTF8_BYTES);
        let mut overlong_req = valid_9_to_12.clone();
        overlong_req.candidates = vec![RankCandidatePayload {
            stable_id: 201,
            text: overlong_text.clone(),
            base_score: -1.0,
            base_rank: 0,
            consumed_input_bytes: letter_count,
        }];
        assert_eq!(
            overlong_req.encode(),
            Err(ProtocolError::InvalidRankRequest("candidate"))
        );

        // Wire-level decode must also reject a 13-char candidate.
        let pinyin_bytes = normalized_pinyin.as_bytes();
        let mut crafted = vec![0_u8; RANK_REQUEST_FIXED_BYTES];
        put_u16(&mut crafted, 0, RANK_SCHEMA_VERSION);
        put_u16(&mut crafted, 2, 45);
        put_u64(&mut crafted, 4, 5);
        put_u64(&mut crafted, 12, 9);
        put_u16(&mut crafted, 20, pinyin_bytes.len() as u16);
        put_u16(&mut crafted, 22, 0);
        crafted[24] = 1;
        crafted[25] = 12;
        crafted.extend_from_slice(pinyin_bytes);
        let cand_start = crafted.len();
        crafted.resize(cand_start + RANK_CANDIDATE_FIXED_BYTES, 0);
        put_u64(&mut crafted, cand_start, 201);
        put_u32(&mut crafted, cand_start + 8, (-1.0_f32).to_bits());
        crafted[cand_start + 12] = 0;
        put_u16(&mut crafted, cand_start + 14, letter_count);
        put_u16(&mut crafted, cand_start + 16, overlong_text.len() as u16);
        crafted.extend_from_slice(overlong_text.as_bytes());
        assert_eq!(
            RankRequestPayload::decode(&crafted),
            Err(ProtocolError::InvalidRankRequest("candidate"))
        );

        // Verify v1 and v2 neural host model labels round-trip through RankResponsePayload.
        for (model_id, model_version) in [
            ("cnime-host-neural", "1"),
            ("cnime-host-neural-v2", "2-w1.85"),
        ] {
            let resp = RankResponsePayload {
                context_epoch: 5,
                pool_revision: 9,
                model_id: model_id.to_owned(),
                model_version: model_version.to_owned(),
                inference_us: 320,
                scores: vec![RankScorePayload {
                    stable_id: 104,
                    score: -1.5,
                }],
            };
            let wire = resp.encode().expect("model label encodes");
            assert_eq!(
                RankResponsePayload::decode(&wire).expect("model label decodes"),
                resp
            );
        }
    }

    #[test]
    fn typed_payload_decoders_do_not_panic_on_deterministic_arbitrary_bytes() {
        let mut state = 0xC0DE_5EED_u64;
        for length in 0..=MAX_FRAME_BYTES.min(2_048) {
            let mut input = vec![0_u8; length];
            for byte in &mut input {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                *byte = state as u8;
            }
            let _ = RankRequestPayload::decode(&input);
            let _ = RankResponsePayload::decode(&input);
            let _ = DecodeRequestPayload::decode(&input);
            let _ = DecodeResponsePayload::decode(&input);
            let _ = CandidateFeedbackRequestPayload::decode(&input);
            let _ = CandidateFeedbackResponsePayload::decode(&input);
        }
    }

    #[test]
    fn candidate_feedback_is_fixed_width_and_contains_only_a_stable_id() {
        let request = CandidateFeedbackRequestPayload {
            stable_id: 0x1122_3344_5566_7788,
        };
        let encoded = request.encode().expect("valid feedback request");
        assert_eq!(
            encoded.len(),
            CandidateFeedbackRequestPayload::PAYLOAD_BYTES
        );
        assert_eq!(
            CandidateFeedbackRequestPayload::decode(&encoded),
            Ok(request)
        );
        assert_eq!(
            CandidateFeedbackRequestPayload { stable_id: 0 }.encode(),
            Err(ProtocolError::InvalidCandidateFeedback(
                "zero stable candidate ID"
            ))
        );

        for outcome in [
            CandidateFeedbackOutcome::Updated,
            CandidateFeedbackOutcome::SuppressedDisabled,
            CandidateFeedbackOutcome::UnknownCandidate,
            CandidateFeedbackOutcome::PersistFailed,
        ] {
            let payload = CandidateFeedbackResponsePayload { outcome };
            assert_eq!(
                CandidateFeedbackResponsePayload::decode(&payload.encode()),
                Ok(payload)
            );
        }
    }

    #[test]
    fn rank_response_rejects_unknown_ids_at_api_layer_but_bounds_wire_values() {
        let mut invalid = RankResponsePayload {
            context_epoch: 2,
            pool_revision: 3,
            model_id: "cnime/model".to_owned(),
            model_version: "0.1.0".to_owned(),
            inference_us: 7,
            scores: vec![
                RankScorePayload {
                    stable_id: 1,
                    score: 1.0,
                },
                RankScorePayload {
                    stable_id: 2,
                    score: f32::INFINITY,
                },
            ],
        };
        assert_eq!(
            invalid.encode(),
            Err(ProtocolError::InvalidRankResponse("score"))
        );
        invalid.scores[1].score = 2.0;
        invalid.scores[1].stable_id = 1;
        assert_eq!(
            invalid.encode(),
            Err(ProtocolError::InvalidRankResponse("score"))
        );
        invalid.scores[1].stable_id = 2;
        let mut trailing = invalid.encode().expect("valid response");
        trailing.push(0);
        assert_eq!(
            RankResponsePayload::decode(&trailing),
            Err(ProtocolError::InvalidRankResponse("trailing bytes"))
        );
    }

    #[test]
    fn deterministic_random_bytes_never_escape_protocol_bounds() {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        for length in 0..=256 {
            let mut input = vec![0_u8; length];
            for byte in &mut input {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                *byte = state.to_le_bytes()[0];
            }
            let mut decoder = FrameDecoder::default();
            let _ = decoder.push(&input);
            assert!(decoder.buffered_len() <= MAX_BUFFERED_BYTES);
        }
    }

    #[test]
    fn traditional_config_and_command_roundtrip_without_leaking_new_flags_to_old_tips() {
        let command = InputConfigCommand {
            field: InputConfigField::Traditional,
            enabled: true,
        };
        assert_eq!(InputConfigCommand::decode(&command.encode()), Ok(command));
        let snapshot = InputConfigSnapshot {
            revision: 7,
            flags: InputConfigSnapshot::default().flags | INPUT_CONFIG_FLAG_TRADITIONAL,
        };
        assert!(
            InputConfigSnapshot::decode(&snapshot.encode_for_minor(10).unwrap())
                .unwrap()
                .traditional()
        );
        let legacy = InputConfigSnapshot::decode(&snapshot.encode_for_minor(4).unwrap()).unwrap();
        assert!(!legacy.traditional());
        assert_eq!(legacy.flags, InputConfigSnapshot::default().flags);
        assert_eq!(legacy.revision, 7);
        let command = FrontendCommandPayload {
            kind: FrontendCommandKind::ToggleTraditional,
            session_id: 4,
            command_id: 5,
        };
        assert_eq!(
            FrontendCommandPayload::decode(&command.encode().unwrap()),
            Ok(command)
        );
    }

    #[test]
    fn input_config_command_and_snapshot_are_fixed_width_and_strict() {
        let command = InputConfigCommand {
            field: InputConfigField::FullWidthPunctuation,
            enabled: false,
        };
        let encoded = command.encode();
        assert_eq!(InputConfigCommand::decode(&encoded), Ok(command));
        let mut invalid_command = encoded;
        invalid_command[7] = 1;
        assert!(InputConfigCommand::decode(&invalid_command).is_err());

        let snapshot = InputConfigSnapshot::default();
        let encoded = snapshot.encode().expect("default snapshot encodes");
        assert_eq!(InputConfigSnapshot::decode(&encoded), Ok(snapshot));
        assert!(snapshot.chinese_mode());
        assert!(snapshot.full_width_punctuation());
        assert!(snapshot.shift_toggle());

        let mut invalid_snapshot = encoded;
        invalid_snapshot[2] |= 0x80;
        assert!(InputConfigSnapshot::decode(&invalid_snapshot).is_err());
    }

    #[test]
    fn frontend_status_and_command_round_trip() {
        let status = FrontendStatusPayload {
            flags: FRONTEND_STATUS_FLAG_ACTIVE
                | FRONTEND_STATUS_FLAG_FOCUSED
                | FRONTEND_STATUS_FLAG_CHINESE_MODE
                | FRONTEND_STATUS_FLAG_FULL_WIDTH_PUNCTUATION,
            process_id: 41,
            thread_id: 7,
            session_id: 9,
            revision: 3,
            host_window: 0,
        };
        let encoded = status.encode().expect("status encodes");
        assert_eq!(FrontendStatusPayload::decode(&encoded), Ok(status));
        assert!(status.active());
        assert!(status.focused());
        assert!(status.chinese_mode());

        let command = FrontendCommandPayload {
            kind: FrontendCommandKind::SetDirect,
            session_id: status.session_id,
            command_id: 11,
        };
        let encoded = command.encode().expect("command encodes");
        assert_eq!(FrontendCommandPayload::decode(&encoded), Ok(command));
    }

    #[test]
    fn frontend_status_carries_typing_counters_only_in_the_negotiated_schema() {
        let status = FrontendStatusPayload {
            flags: FRONTEND_STATUS_FLAG_ACTIVE,
            process_id: 41,
            thread_id: 7,
            session_id: 9,
            revision: 3,
            host_window: 0,
        };
        let typing = TypingCounters {
            units: u32::MAX,
            composing_ms: 12_345,
        };
        let encoded = status.encode_with_typing(typing).expect("status encodes");
        assert_eq!(
            FrontendStatusPayload::decode_with_typing(&encoded),
            Ok((status, Some(typing)))
        );
        // A host without the capability never sees this schema, and would reject it outright.
        assert!(FrontendStatusPayload::decode(&encoded).is_err());
        let plain = status.encode().expect("status encodes");
        assert_eq!(
            FrontendStatusPayload::decode_with_typing(&plain),
            Ok((status, None))
        );

        let mut wrong_schema = encoded;
        put_u16(&mut wrong_schema, 0, FRONTEND_STATUS_SCHEMA_VERSION);
        assert!(FrontendStatusPayload::decode_with_typing(&wrong_schema).is_err());
        let mut reserved = encoded;
        reserved[12] = 1;
        assert!(FrontendStatusPayload::decode_with_typing(&reserved).is_err());
        assert!(FrontendStatusPayload::decode_with_typing(&encoded[..44]).is_err());
    }

    #[test]
    fn frontend_command_rejects_inconsistent_none_identity() {
        assert!(
            FrontendCommandPayload {
                kind: FrontendCommandKind::None,
                session_id: 9,
                command_id: 1,
            }
            .encode()
            .is_err()
        );
        assert!(FrontendCommandPayload::none(0).encode().is_err());
    }

    #[test]
    fn context_snapshot_round_trips_with_unicode_text() {
        let snapshot = ContextSnapshotPayload {
            context_epoch: 17,
            revision: 23,
            source: ContextSnapshotSource::DocumentSnapshot,
            text: "前文 alpha，下一段。".to_string(),
        };

        let encoded = snapshot.encode().expect("snapshot encodes");
        assert_eq!(ContextSnapshotPayload::decode(&encoded), Ok(snapshot));
    }

    #[test]
    fn context_snapshot_rejects_invalid_source_and_unavailable_text() {
        let unavailable = ContextSnapshotPayload {
            context_epoch: 1,
            revision: 1,
            source: ContextSnapshotSource::Unavailable,
            text: "must be empty".to_string(),
        };
        assert_eq!(
            unavailable.encode(),
            Err(ProtocolError::InvalidContextSnapshot(
                "non-context source with text"
            ))
        );

        let sensitive = ContextSnapshotPayload {
            context_epoch: 2,
            revision: 3,
            source: ContextSnapshotSource::SensitiveBaseOnly,
            text: String::new(),
        };
        assert_eq!(
            ContextSnapshotPayload::decode(
                &sensitive.encode().expect("sensitive snapshot encodes")
            ),
            Ok(sensitive)
        );

        let valid = ContextSnapshotPayload {
            context_epoch: 1,
            revision: 2,
            source: ContextSnapshotSource::SuffixOnly,
            text: "上下文".to_string(),
        };
        let mut encoded = valid.encode().expect("valid snapshot encodes");
        encoded[2] = u8::MAX;
        assert_eq!(
            ContextSnapshotPayload::decode(&encoded),
            Err(ProtocolError::InvalidContextSnapshot("unknown source"))
        );
    }

    #[test]
    fn rmb_slash_query_validates_and_encodes_without_opening_arbitrary_dots() {
        assert!(is_rmb_slash_query("/rmb1234.56"));
        assert!(is_valid_slash_query("/rmb1234.56"));
        assert!(is_valid_slash_query("/rmb0."));
        assert!(is_valid_raw_pinyin("/rmb1234.56"));
        assert!(!is_valid_slash_query("/foo.txt"));
        assert!(!is_valid_raw_pinyin("/foo.txt"));
        assert!(!is_valid_slash_query("/rmb.5"));
        assert!(!is_valid_slash_query("/rmb1234.567"));

        let req = DecodeRequestPayload {
            context_epoch: 3,
            deadline_ms: 45,
            max_candidates: 8,
            raw_pinyin: "/rmb1234.56".to_owned(),
            left_context: String::new(),
            converted_prefix: String::new(),
            right_context: String::new(),
            document_right_context: String::new(),
            expected_engine_generation_id: None,
        };
        let bytes = req.encode().expect("rmb slash decode request encodes");
        assert_eq!(DecodeRequestPayload::decode(&bytes), Ok(req));
    }

    #[test]
    fn golden_5_p2p_v2_frame_header_and_cancel_payload_strict_isolation() {
        let cancel = CancelPayload {
            canceled_request_kind: MessageKind::RankRequest as u16,
            reason_code: CANCEL_REASON_SUPERSEDED,
        };
        let cancel_bytes = cancel.encode();
        assert_eq!(cancel_bytes, [10, 0, 1, 0]);
        assert_eq!(CancelPayload::decode(&cancel_bytes), Ok(cancel));
        assert!(CancelPayload::decode(&cancel_bytes[..3]).is_err());

        let frame = Frame::new_p2p_v2(
            MessageKind::Cancel,
            cancel_bytes.to_vec(),
            11,
            22,
            33,
            44,
        )
        .expect("p2p v2 frame");
        let encoded = frame.encode_p2p_v2().expect("encode p2p v2");
        assert_eq!(
            &encoded[0..8],
            &[0x43, 0x4e, 0x49, 0x50, 0x02, 0x00, 0x00, 0x00]
        );
        let decoded = Frame::decode_p2p_v2(&encoded).expect("decode p2p v2");
        assert_eq!(decoded, frame);

        // Local Named Pipe (1, 13) frame fed into decode_p2p_v2 MUST fail with IncompatibleMajor(1).
        let local_frame = Frame::new(MessageKind::RankRequest, vec![1, 2, 3], 1, 2, 3, 4)
            .expect("local frame");
        let local_bytes = local_frame.encode().expect("encode local");
        assert_eq!(
            FrameHeader::decode_p2p_v2(&local_bytes),
            Err(ProtocolError::IncompatibleMajor(1))
        );
        assert_eq!(
            Frame::decode_p2p_v2(&local_bytes),
            Err(ProtocolError::IncompatibleMajor(1))
        );

        // P2P v2 (2, 0) frame fed into local Named Pipe decode MUST fail with IncompatibleMajor(2).
        assert_eq!(
            FrameHeader::decode(&encoded),
            Err(ProtocolError::IncompatibleMajor(2))
        );

        // Non-zero minor (2, 1) MUST be rejected strictly by decode_p2p_v2.
        let mut bad_minor = encoded.clone();
        bad_minor[6] = 1;
        assert_eq!(
            FrameHeader::decode_p2p_v2(&bad_minor),
            Err(ProtocolError::UnsupportedMinor(1))
        );
    }
}
