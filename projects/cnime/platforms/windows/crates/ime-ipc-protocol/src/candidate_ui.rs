use super::*;

pub const CANDIDATE_UI_FLAG_PREDICTION_MODE: u16 = 1 << 0;
pub const CANDIDATE_UI_FLAG_HIGHLIGHT_SELECTION: u16 = 1 << 1;
pub const CANDIDATE_UI_FLAG_HAS_PREV_PAGE: u16 = 1 << 2;
pub const CANDIDATE_UI_FLAG_HAS_NEXT_PAGE: u16 = 1 << 3;
pub const CANDIDATE_UI_FLAG_SELECTED_PRESENT: u16 = 1 << 4;
pub const CANDIDATE_UI_FLAG_HAS_SUBTITLES: u16 = 1 << 5;
pub const CANDIDATE_UI_KNOWN_FLAGS: u16 = CANDIDATE_UI_FLAG_PREDICTION_MODE
    | CANDIDATE_UI_FLAG_HIGHLIGHT_SELECTION
    | CANDIDATE_UI_FLAG_HAS_PREV_PAGE
    | CANDIDATE_UI_FLAG_HAS_NEXT_PAGE
    | CANDIDATE_UI_FLAG_SELECTED_PRESENT
    | CANDIDATE_UI_FLAG_HAS_SUBTITLES;
pub const CANDIDATE_UI_LEGACY_FLAGS: u16 = CANDIDATE_UI_FLAG_PREDICTION_MODE
    | CANDIDATE_UI_FLAG_HIGHLIGHT_SELECTION
    | CANDIDATE_UI_FLAG_HAS_PREV_PAGE
    | CANDIDATE_UI_FLAG_HAS_NEXT_PAGE
    | CANDIDATE_UI_FLAG_SELECTED_PRESENT;

pub const MAX_CANDIDATE_UI_PREEDIT_UTF8_BYTES: usize = 256;
pub const MAX_CANDIDATE_UI_ANNOTATION_UTF8_BYTES: usize = 128;
pub const MAX_CANDIDATE_UI_ACTION_WAIT_MS: u16 = 5_000;

const UPDATE_FIXED_BYTES: usize = 78;
const ROW_FIXED_BYTES: usize = 14;
const ACK_BYTES: usize = 4;
const ACTION_WAIT_BYTES: usize = 16;
const ACTION_BYTES: usize = 44;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum CandidateUiPhase {
    Show = 1,
    Pending = 2,
    Hide = 3,
}

impl TryFrom<u8> for CandidateUiPhase {
    type Error = ProtocolError;

    fn try_from(value: u8) -> Result<Self, ProtocolError> {
        match value {
            1 => Ok(Self::Show),
            2 => Ok(Self::Pending),
            3 => Ok(Self::Hide),
            _ => Err(ProtocolError::InvalidCandidateUi("phase")),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum CandidateUiWaitingHint {
    None = 0,
    Waiting = 1,
    WaitingHelp = 2,
}

impl TryFrom<u8> for CandidateUiWaitingHint {
    type Error = ProtocolError;

    fn try_from(value: u8) -> Result<Self, ProtocolError> {
        match value {
            0 => Ok(Self::None),
            1 => Ok(Self::Waiting),
            2 => Ok(Self::WaitingHelp),
            _ => Err(ProtocolError::InvalidCandidateUi("waiting_hint")),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CandidateUiRowPayload {
    pub number: u8,
    pub candidate_id: u64,
    pub partial: bool,
    pub text: String,
    pub annotation: Option<String>,
    pub subtitle: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CandidateUiUpdatePayload {
    pub frontend_session_id: u64,
    pub thread_id: u32,
    pub context_id: u64,
    pub context_epoch: u64,
    pub generation: u64,
    pub revision: u64,
    pub phase: CandidateUiPhase,
    pub host_hwnd: u64,
    pub anchor_rect: [i32; 4],
    pub prediction_mode: bool,
    pub highlight_selection: bool,
    pub has_prev_page: bool,
    pub has_next_page: bool,
    pub selected_row: Option<u8>,
    pub waiting_hint: CandidateUiWaitingHint,
    pub preedit: String,
    pub rows: Vec<CandidateUiRowPayload>,
    pub rerank_preview: Option<RerankPreviewPayload>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CandidateUiAckPayload {
    pub accepted: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CandidateUiActionWaitPayload {
    pub frontend_session_id: u64,
    pub thread_id: u32,
    pub wait_timeout_ms: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum CandidateUiActionKind {
    None = 0,
    Select = 1,
    SelectAndFinalize = 2,
    PagePrev = 3,
    PageNext = 4,
    Abort = 5,
}

impl TryFrom<u8> for CandidateUiActionKind {
    type Error = ProtocolError;

    fn try_from(value: u8) -> Result<Self, ProtocolError> {
        match value {
            0 => Ok(Self::None),
            1 => Ok(Self::Select),
            2 => Ok(Self::SelectAndFinalize),
            3 => Ok(Self::PagePrev),
            4 => Ok(Self::PageNext),
            5 => Ok(Self::Abort),
            _ => Err(ProtocolError::InvalidCandidateUi("action kind")),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CandidateUiActionPayload {
    pub kind: CandidateUiActionKind,
    pub frontend_session_id: u64,
    pub context_id: u64,
    pub context_epoch: u64,
    pub generation: u64,
    pub candidate_id: u64,
}

impl CandidateUiUpdatePayload {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.frontend_session_id == 0
            || self.preedit.len() > MAX_CANDIDATE_UI_PREEDIT_UTF8_BYTES
            || self.rows.len() > MAX_CANDIDATES
            || self
                .selected_row
                .is_some_and(|idx| usize::from(idx) >= self.rows.len())
        {
            return Err(ProtocolError::InvalidCandidateUi("update header"));
        }
        for row in &self.rows {
            if row.candidate_id == 0
                || row.text.is_empty()
                || row.text.len() > MAX_DECODE_CANDIDATE_UTF8_BYTES
                || row
                    .annotation
                    .as_ref()
                    .is_some_and(|a| a.is_empty() || a.len() > MAX_CANDIDATE_UI_ANNOTATION_UTF8_BYTES)
                || row.subtitle.as_ref().is_some_and(|s| {
                    s.is_empty()
                        || s.len() > MAX_CANDIDATE_SUBTITLE_UTF8_BYTES
                        || s.chars().any(char::is_control)
                })
            {
                return Err(ProtocolError::InvalidCandidateUi("update row"));
            }
        }
        if let Some(preview) = &self.rerank_preview {
            preview.validate()?;
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        self.encode_for_minor(PROTOCOL_MINOR)
    }

    pub fn encode_for_minor(&self, protocol_minor: u16) -> Result<Vec<u8>, ProtocolError> {
        validate_protocol_minor(protocol_minor)?;
        self.validate()?;
        let rerank_bytes = match &self.rerank_preview {
            Some(preview) => preview.encode()?,
            None => Vec::new(),
        };
        let mut flags = 0_u16;
        if self.prediction_mode {
            flags |= CANDIDATE_UI_FLAG_PREDICTION_MODE;
        }
        if self.highlight_selection {
            flags |= CANDIDATE_UI_FLAG_HIGHLIGHT_SELECTION;
        }
        if self.has_prev_page {
            flags |= CANDIDATE_UI_FLAG_HAS_PREV_PAGE;
        }
        if self.has_next_page {
            flags |= CANDIDATE_UI_FLAG_HAS_NEXT_PAGE;
        }
        let selected_row = if let Some(idx) = self.selected_row {
            flags |= CANDIDATE_UI_FLAG_SELECTED_PRESENT;
            idx
        } else {
            0
        };
        let emit_subtitles = protocol_minor >= CANDIDATE_SUBTITLE_PROTOCOL_MINOR
            && self
                .rows
                .iter()
                .any(|row| row.subtitle.as_deref().is_some_and(|s| !s.is_empty()));
        if emit_subtitles {
            flags |= CANDIDATE_UI_FLAG_HAS_SUBTITLES;
        }
        let subtitle_bytes = if emit_subtitles {
            self.rows
                .iter()
                .map(|r| 1 + r.subtitle.as_deref().map_or(0, str::len))
                .sum()
        } else {
            0
        };
        let mut out = Vec::with_capacity(
            UPDATE_FIXED_BYTES
                + self.preedit.len()
                + self.rows.len() * 32
                + rerank_bytes.len()
                + subtitle_bytes,
        );
        out.resize(UPDATE_FIXED_BYTES, 0);
        put_u64(&mut out, 0, self.frontend_session_id);
        put_u32(&mut out, 8, self.thread_id);
        put_u64(&mut out, 12, self.context_id);
        put_u64(&mut out, 20, self.context_epoch);
        put_u64(&mut out, 28, self.generation);
        put_u64(&mut out, 36, self.revision);
        put_u64(&mut out, 44, self.host_hwnd);
        for (i, coord) in self.anchor_rect.iter().enumerate() {
            put_u32(&mut out, 52 + i * 4, *coord as u32);
        }
        out[68] = self.phase as u8;
        out[69] = self.waiting_hint as u8;
        put_u16(&mut out, 70, flags);
        out[72] = selected_row;
        out[73] = self.rows.len() as u8;
        put_u16(&mut out, 74, self.preedit.len() as u16);
        let rerank_len = u16::try_from(rerank_bytes.len())
            .map_err(|_| ProtocolError::PayloadTooLarge(rerank_bytes.len()))?;
        put_u16(&mut out, 76, rerank_len);
        out.extend_from_slice(self.preedit.as_bytes());
        for row in &self.rows {
            let start = out.len();
            out.resize(start + ROW_FIXED_BYTES, 0);
            out[start] = row.number;
            out[start + 1] = u8::from(row.partial);
            put_u64(&mut out, start + 2, row.candidate_id);
            put_u16(&mut out, start + 10, row.text.len() as u16);
            let ann_len = row.annotation.as_ref().map_or(0_u16, |a| a.len() as u16);
            put_u16(&mut out, start + 12, ann_len);
            out.extend_from_slice(row.text.as_bytes());
            if let Some(annotation) = &row.annotation {
                out.extend_from_slice(annotation.as_bytes());
            }
        }
        out.extend_from_slice(&rerank_bytes);
        if emit_subtitles {
            for row in &self.rows {
                match row.subtitle.as_deref().filter(|s| !s.is_empty()) {
                    Some(sub) => {
                        out.push(sub.len() as u8);
                        out.extend_from_slice(sub.as_bytes());
                    }
                    None => out.push(0),
                }
            }
        }
        validate_payload_len(out.len())?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        Self::decode_for_minor(bytes, PROTOCOL_MINOR)
    }

    pub fn decode_for_minor(bytes: &[u8], protocol_minor: u16) -> Result<Self, ProtocolError> {
        validate_protocol_minor(protocol_minor)?;
        let mut offset = 0;
        let fixed = take_bytes(bytes, &mut offset, UPDATE_FIXED_BYTES, "candidate ui update")?;
        let frontend_session_id = get_u64(fixed, 0);
        let thread_id = get_u32(fixed, 8);
        let context_id = get_u64(fixed, 12);
        let context_epoch = get_u64(fixed, 20);
        let generation = get_u64(fixed, 28);
        let revision = get_u64(fixed, 36);
        let host_hwnd = get_u64(fixed, 44);
        let anchor_rect = [
            get_u32(fixed, 52) as i32,
            get_u32(fixed, 56) as i32,
            get_u32(fixed, 60) as i32,
            get_u32(fixed, 64) as i32,
        ];
        let phase = CandidateUiPhase::try_from(fixed[68])?;
        let waiting_hint = CandidateUiWaitingHint::try_from(fixed[69])?;
        let flags = get_u16(fixed, 70);
        let allowed_flags = if protocol_minor >= CANDIDATE_SUBTITLE_PROTOCOL_MINOR {
            CANDIDATE_UI_KNOWN_FLAGS
        } else {
            CANDIDATE_UI_LEGACY_FLAGS
        };
        if flags & !allowed_flags != 0 {
            return Err(ProtocolError::InvalidCandidateUi("unknown flags"));
        }
        let selected_row = if flags & CANDIDATE_UI_FLAG_SELECTED_PRESENT != 0 {
            Some(fixed[72])
        } else {
            if fixed[72] != 0 {
                return Err(ProtocolError::InvalidCandidateUi("selected_row without flag"));
            }
            None
        };
        let row_count = usize::from(fixed[73]);
        if row_count > MAX_CANDIDATES {
            return Err(ProtocolError::InvalidCandidateUi("row count"));
        }
        let preedit_len = usize::from(get_u16(fixed, 74));
        let rerank_len = usize::from(get_u16(fixed, 76));
        let preedit = take_utf8(bytes, &mut offset, preedit_len, "candidate ui preedit")?.to_owned();
        let mut rows = Vec::with_capacity(row_count);
        for _ in 0..row_count {
            let row_fixed = take_bytes(bytes, &mut offset, ROW_FIXED_BYTES, "candidate ui row")?;
            let partial = match row_fixed[1] {
                0 => false,
                1 => true,
                _ => return Err(ProtocolError::InvalidCandidateUi("row partial")),
            };
            let text_len = usize::from(get_u16(row_fixed, 10));
            let ann_len = usize::from(get_u16(row_fixed, 12));
            let text = take_utf8(bytes, &mut offset, text_len, "candidate ui row text")?.to_owned();
            let annotation = if ann_len == 0 {
                None
            } else {
                Some(
                    take_utf8(bytes, &mut offset, ann_len, "candidate ui row annotation")?
                        .to_owned(),
                )
            };
            rows.push(CandidateUiRowPayload {
                number: row_fixed[0],
                candidate_id: get_u64(row_fixed, 2),
                partial,
                text,
                annotation,
                subtitle: None,
            });
        }
        let rerank_preview = if rerank_len == 0 {
            None
        } else {
            let rerank_slice =
                take_bytes(bytes, &mut offset, rerank_len, "candidate ui rerank preview")?;
            Some(RerankPreviewPayload::decode(rerank_slice)?)
        };
        if flags & CANDIDATE_UI_FLAG_HAS_SUBTITLES != 0 {
            for row in &mut rows {
                let sub_len = usize::from(
                    take_bytes(bytes, &mut offset, 1, "candidate ui row subtitle len")?[0],
                );
                if sub_len > 0 {
                    row.subtitle = Some(
                        take_utf8(bytes, &mut offset, sub_len, "candidate ui row subtitle")?
                            .to_owned(),
                    );
                }
            }
        }
        if offset != bytes.len() {
            return Err(ProtocolError::InvalidCandidateUi("trailing bytes"));
        }
        let value = Self {
            frontend_session_id,
            thread_id,
            context_id,
            context_epoch,
            generation,
            revision,
            phase,
            host_hwnd,
            anchor_rect,
            prediction_mode: flags & CANDIDATE_UI_FLAG_PREDICTION_MODE != 0,
            highlight_selection: flags & CANDIDATE_UI_FLAG_HIGHLIGHT_SELECTION != 0,
            has_prev_page: flags & CANDIDATE_UI_FLAG_HAS_PREV_PAGE != 0,
            has_next_page: flags & CANDIDATE_UI_FLAG_HAS_NEXT_PAGE != 0,
            selected_row,
            waiting_hint,
            preedit,
            rows,
            rerank_preview,
        };
        value.validate()?;
        Ok(value)
    }
}

impl CandidateUiAckPayload {
    pub fn encode(&self) -> Vec<u8> {
        vec![u8::from(self.accepted), 0, 0, 0]
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() != ACK_BYTES {
            return Err(ProtocolError::InvalidPayloadLength {
                kind: MessageKind::CandidateUiAck,
                expected: ACK_BYTES,
                actual: bytes.len(),
            });
        }
        if bytes[1..4] != [0, 0, 0] {
            return Err(ProtocolError::InvalidCandidateUi("ack reserved bytes"));
        }
        let accepted = match bytes[0] {
            0 => false,
            1 => true,
            _ => return Err(ProtocolError::InvalidCandidateUi("ack accepted")),
        };
        Ok(Self { accepted })
    }
}

impl CandidateUiActionWaitPayload {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.frontend_session_id == 0
            || self.wait_timeout_ms == 0
            || self.wait_timeout_ms > MAX_CANDIDATE_UI_ACTION_WAIT_MS
        {
            return Err(ProtocolError::InvalidCandidateUi("action wait"));
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        self.validate()?;
        let mut out = vec![0_u8; ACTION_WAIT_BYTES];
        put_u64(&mut out, 0, self.frontend_session_id);
        put_u32(&mut out, 8, self.thread_id);
        put_u16(&mut out, 12, self.wait_timeout_ms);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() != ACTION_WAIT_BYTES {
            return Err(ProtocolError::InvalidPayloadLength {
                kind: MessageKind::CandidateUiActionWait,
                expected: ACTION_WAIT_BYTES,
                actual: bytes.len(),
            });
        }
        if bytes[14..16] != [0, 0] {
            return Err(ProtocolError::InvalidCandidateUi("action wait reserved"));
        }
        let value = Self {
            frontend_session_id: get_u64(bytes, 0),
            thread_id: get_u32(bytes, 8),
            wait_timeout_ms: get_u16(bytes, 12),
        };
        value.validate()?;
        Ok(value)
    }
}

impl CandidateUiActionPayload {
    pub fn none(frontend_session_id: u64) -> Self {
        Self {
            kind: CandidateUiActionKind::None,
            frontend_session_id,
            context_id: 0,
            context_epoch: 0,
            generation: 0,
            candidate_id: 0,
        }
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.frontend_session_id == 0 {
            return Err(ProtocolError::InvalidCandidateUi("action session"));
        }
        if matches!(
            self.kind,
            CandidateUiActionKind::Select | CandidateUiActionKind::SelectAndFinalize
        ) && (self.context_id == 0 || self.candidate_id == 0)
        {
            return Err(ProtocolError::InvalidCandidateUi("action candidate"));
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        self.validate()?;
        let mut out = vec![0_u8; ACTION_BYTES];
        out[0] = self.kind as u8;
        put_u64(&mut out, 4, self.frontend_session_id);
        put_u64(&mut out, 12, self.context_id);
        put_u64(&mut out, 20, self.context_epoch);
        put_u64(&mut out, 28, self.generation);
        put_u64(&mut out, 36, self.candidate_id);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() != ACTION_BYTES {
            return Err(ProtocolError::InvalidPayloadLength {
                kind: MessageKind::CandidateUiAction,
                expected: ACTION_BYTES,
                actual: bytes.len(),
            });
        }
        if bytes[1..4] != [0, 0, 0] {
            return Err(ProtocolError::InvalidCandidateUi("action reserved"));
        }
        let value = Self {
            kind: CandidateUiActionKind::try_from(bytes[0])?,
            frontend_session_id: get_u64(bytes, 4),
            context_id: get_u64(bytes, 12),
            context_epoch: get_u64(bytes, 20),
            generation: get_u64(bytes, 28),
            candidate_id: get_u64(bytes, 36),
        };
        value.validate()?;
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_ui_update_round_trips_with_rows_and_rerank_preview() {
        let payload = CandidateUiUpdatePayload {
            frontend_session_id: 7,
            thread_id: 42,
            context_id: 3,
            context_epoch: 5,
            generation: 9,
            revision: 11,
            phase: CandidateUiPhase::Show,
            host_hwnd: 0x1234_5678,
            anchor_rect: [100, 200, 102, 220],
            prediction_mode: false,
            highlight_selection: true,
            has_prev_page: false,
            has_next_page: true,
            selected_row: Some(0),
            waiting_hint: CandidateUiWaitingHint::Waiting,
            preedit: "ni'hao".to_owned(),
            rows: vec![
                CandidateUiRowPayload {
                    number: 1,
                    candidate_id: 101,
                    partial: false,
                    text: "你好".to_owned(),
                    annotation: Some("主候选".to_owned()),
                    subtitle: Some("杜甫·春望".to_owned()),
                },
                CandidateUiRowPayload {
                    number: 2,
                    candidate_id: 102,
                    partial: true,
                    text: "你".to_owned(),
                    annotation: None,
                    subtitle: None,
                },
            ],
            rerank_preview: Some(RerankPreviewPayload {
                candidates: vec![DecodeCandidatePayload {
                    stable_id: 101,
                    text: "你好".to_owned(),
                    score: 1.5,
                    base_rank: 0,
                    consumed_input_bytes: 5,
                }],
                primary_ranks: vec![1],
            }),
        };
        let encoded = payload.encode().expect("encode");
        let decoded = CandidateUiUpdatePayload::decode(&encoded).expect("decode");
        assert_eq!(decoded, payload);

        let encoded_12 = payload.encode_for_minor(12).expect("encode 12");
        let decoded_12 =
            CandidateUiUpdatePayload::decode_for_minor(&encoded_12, 12).expect("decode 12");
        assert!(decoded_12.rows.iter().all(|r| r.subtitle.is_none()));
    }

    #[test]
    fn candidate_ui_rejects_malformed_inputs_and_out_of_bounds_selection() {
        let mut payload = CandidateUiUpdatePayload {
            frontend_session_id: 1,
            thread_id: 1,
            context_id: 1,
            context_epoch: 1,
            generation: 1,
            revision: 1,
            phase: CandidateUiPhase::Show,
            host_hwnd: 0,
            anchor_rect: [0, 0, 0, 0],
            prediction_mode: false,
            highlight_selection: false,
            has_prev_page: false,
            has_next_page: false,
            selected_row: Some(0),
            waiting_hint: CandidateUiWaitingHint::None,
            preedit: String::new(),
            rows: Vec::new(),
            rerank_preview: None,
        };
        assert!(payload.encode().is_err());
        payload.selected_row = None;
        let bytes = payload.encode().expect("valid empty hide/pending");
        let mut with_trailing = bytes.clone();
        with_trailing.push(0);
        assert!(CandidateUiUpdatePayload::decode(&with_trailing).is_err());

        let wait = CandidateUiActionWaitPayload {
            frontend_session_id: 9,
            thread_id: 77,
            wait_timeout_ms: 2_500,
        };
        assert_eq!(
            CandidateUiActionWaitPayload::decode(&wait.encode().unwrap()).unwrap(),
            wait
        );
        let action = CandidateUiActionPayload {
            kind: CandidateUiActionKind::SelectAndFinalize,
            frontend_session_id: 9,
            context_id: 3,
            context_epoch: 4,
            generation: 5,
            candidate_id: 88,
        };
        assert_eq!(
            CandidateUiActionPayload::decode(&action.encode().unwrap()).unwrap(),
            action
        );
        let ack = CandidateUiAckPayload { accepted: true };
        assert_eq!(CandidateUiAckPayload::decode(&ack.encode()).unwrap(), ack);
    }
}
