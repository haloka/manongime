use super::*;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};

fn candidates(rows: &[ime_ipc_protocol::DecodeCandidatePayload]) -> serde_json::Value {
    json!(
        rows.iter()
            .map(|row| json!({"text":row.text, "score":row.score,
        "consumed_input_bytes":row.consumed_input_bytes}))
            .collect::<Vec<_>>()
    )
}

pub(super) fn run(
    client: &PipeClient,
    options: &Options,
    nonce: u64,
    generation: [u8; 32],
    document_right_context_granted: bool,
    cases: &Path,
    output: &Path,
) -> Result<(), Box<dyn Error>> {
    let mut out = BufWriter::new(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)?,
    );
    let mut request_id = 1;
    let mut count = 0;
    let mut ids = std::collections::BTreeSet::new();
    for line in BufReader::new(File::open(cases)?).lines() {
        let case: serde_json::Value = serde_json::from_str(&line?)?;
        let id = case["case_id"].as_str().ok_or("case ID missing")?;
        if !ids.insert(id.to_owned()) {
            return Err("duplicate batch case ID".into());
        }
        let raw = case["raw_pinyin"].as_str().ok_or("raw pinyin missing")?;
        let context = case["context"].as_str().unwrap_or("");
        // Mixed compositions: locked text before the raw pinyin and explicit ASCII after it.
        let converted_prefix = case["converted_prefix"].as_str().unwrap_or("");
        let right_context = case["right_context"].as_str().unwrap_or("");
        // Document text right of the caret, cut the way the TIP cuts it (docs/139).
        let document_right_context = case["document_right_context"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(ime_ipc_protocol::MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_CHARS)
            .take_while(|character| !character.is_control())
            .collect::<String>();
        if !document_right_context.is_empty() && !document_right_context_granted {
            return Err(
                "the Decode host does not read the document text right of the caret".into(),
            );
        }
        // Steps of one composition share a context and advance its generation (docs/114).
        let context_id = case["context_id"].as_u64().unwrap_or(count + 1);
        let generation_id = case["generation"].as_u64().unwrap_or(1);
        let mut row = json!({"case_id":id, "generation":hex(generation), "status":"unsupported_input",
                             "primary":[], "reranked":[], "context":[]});
        if !raw.is_empty()
            && raw.len() <= ime_ipc_protocol::MAX_DECODE_PINYIN_BYTES
            && raw.bytes().all(|b| b.is_ascii_lowercase())
        {
            let snapshot = ime_ipc_protocol::ContextSnapshotPayload {
                context_epoch: 1,
                revision: generation_id,
                source: ime_ipc_protocol::ContextSnapshotSource::DocumentSnapshot,
                text: context
                    .chars()
                    .rev()
                    .take(512)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect(),
            };
            let snapshot_frame = Frame::new_with_minor(
                options.protocol_minor,
                MessageKind::ContextSnapshotUpdate,
                snapshot.encode()?,
                nonce,
                request_id,
                context_id,
                generation_id,
            )?;
            client.write_frame(&snapshot_frame, options.io_timeout)?;
            request_id += 1;
            let payload = DecodeRequestPayload {
                context_epoch: 1,
                deadline_ms: 45,
                max_candidates: u8::try_from(MAX_DECODE_CANDIDATES)?,
                raw_pinyin: raw.into(),
                left_context: context
                    .chars()
                    .rev()
                    .take(ime_ipc_protocol::MAX_DECODE_CONTEXT_CHARS)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect(),
                converted_prefix: converted_prefix.into(),
                right_context: right_context.into(),
                document_right_context,
                expected_engine_generation_id: Some(generation),
            };
            let mut incremental_deadline_steps = 0;
            let mut incremental_deadlines = Vec::new();
            if options.incremental {
                for end in 1..raw.len() {
                    let mut prefix = payload.clone();
                    prefix.raw_pinyin = raw[..end].to_owned();
                    let frame = Frame::new_with_minor(
                        options.protocol_minor,
                        MessageKind::DecodeRequest,
                        prefix.encode()?,
                        nonce,
                        request_id,
                        context_id,
                        generation_id,
                    )?;
                    let prefix_started = Instant::now();
                    client.write_frame(&frame, options.io_timeout)?;
                    let reply = client.read_frame(options.io_timeout)?;
                    check_reply(
                        &reply,
                        options.protocol_minor,
                        MessageKind::DecodeResponse,
                        nonce,
                        request_id,
                        context_id,
                        generation_id,
                    )?;
                    request_id += 1;
                    let prefix_result = DecodeResponsePayload::decode(&reply.payload)?;
                    if prefix_result.engine_generation_id != generation
                        || prefix_result.context_epoch != 1
                    {
                        return Err("incremental batch generation/context mismatch".into());
                    }
                    let prefix_roundtrip = prefix_started.elapsed();
                    if prefix_result.elapsed_us > 45_000
                        || prefix_roundtrip > Duration::from_millis(45)
                    {
                        incremental_deadline_steps += 1;
                        incremental_deadlines.push(
                            json!({"input_bytes":end, "raw_pinyin":&raw[..end],
                            "engine_elapsed_us":prefix_result.elapsed_us,
                            "roundtrip_us":prefix_roundtrip.as_micros() as u64}),
                        );
                    }
                }
            }
            row["incremental"] = json!(options.incremental);
            row["incremental_deadline_steps"] = json!(incremental_deadline_steps);
            row["incremental_deadlines"] = json!(incremental_deadlines);
            let frame = Frame::new_with_minor(
                options.protocol_minor,
                MessageKind::DecodeRequest,
                payload.encode()?,
                nonce,
                request_id,
                context_id,
                generation_id,
            )?;
            let started = Instant::now();
            client.write_frame(&frame, options.io_timeout)?;
            let reply = client.read_frame(options.io_timeout)?;
            let roundtrip_us = started.elapsed().as_micros() as u64;
            check_reply(
                &reply,
                options.protocol_minor,
                MessageKind::DecodeResponse,
                nonce,
                request_id,
                context_id,
                generation_id,
            )?;
            request_id += 1;
            let result = DecodeResponsePayload::decode(&reply.payload)?;
            if result.engine_generation_id != generation || result.context_epoch != 1 {
                return Err("batch decode generation/context mismatch".into());
            }
            row["status"] = json!(if result.status == DecodeStatus::Ready {
                "ready"
            } else {
                "decode_unavailable"
            });
            row["engine_elapsed_us"] = json!(result.elapsed_us);
            row["resolution"] = json!(format!("{:?}", result.resolution).to_ascii_lowercase());
            row["roundtrip_us"] = json!(roundtrip_us);
            row["deadline_exceeded"] = json!(result.elapsed_us > 45_000 || roundtrip_us > 45_000);
            row["primary"] = candidates(&result.candidates);
            // `select_consumed` names a row by its covered input too; with `select_missing_ok`
            // a row that is no longer returned is recorded instead of ending the batch.
            // `select_rank` names a row by its place instead (1 is the first row), as a hasty
            // accept of whatever is shown.
            let consumed = case["select_consumed"].as_u64();
            let ranked = case["select_rank"].as_u64();
            let selected = match ranked {
                Some(rank) => usize::try_from(rank)
                    .ok()
                    .and_then(|rank| rank.checked_sub(1))
                    .and_then(|index| result.candidates.get(index)),
                None => case["select"].as_str().and_then(|text| {
                    result.candidates.iter().find(|candidate| {
                        candidate.text == text
                            && consumed.is_none_or(|bytes| {
                                u64::from(candidate.consumed_input_bytes) == bytes
                            })
                    })
                }),
            };
            let selects = ranked.is_some() || case["select"].is_string();
            if selects && selected.is_none() && case["select_missing_ok"].as_bool() == Some(true) {
                row["feedback"] = json!("NotReturned");
            } else if selects {
                // Feedback for a committed selection, as TSF sends it: the document action that
                // applied it carries the next generation.
                let selected = selected.ok_or("batch select candidate was not returned")?;
                let feedback_generation = generation_id + 1;
                let frame = Frame::new_with_minor(
                    options.protocol_minor,
                    MessageKind::CandidateFeedbackRequest,
                    ime_ipc_protocol::CandidateFeedbackRequestPayload {
                        stable_id: selected.stable_id,
                    }
                    .encode()?
                    .to_vec(),
                    nonce,
                    request_id,
                    context_id,
                    feedback_generation,
                )?;
                client.write_frame(&frame, options.io_timeout)?;
                let reply = client.read_frame(options.io_timeout)?;
                check_reply(
                    &reply,
                    options.protocol_minor,
                    MessageKind::CandidateFeedbackResponse,
                    nonce,
                    request_id,
                    context_id,
                    feedback_generation,
                )?;
                request_id += 1;
                row["feedback"] = json!(format!(
                    "{:?}",
                    ime_ipc_protocol::CandidateFeedbackResponsePayload::decode(&reply.payload)?
                        .outcome
                ));
            }
            if let Some(preview) = result.rerank_preview {
                row["reranked"] = candidates(&preview.candidates);
            }
            row["context_status"] = json!("unavailable");
            if options.context_preview && result.context_rank_ticket != 0 {
                let preview_started = Instant::now();
                for _ in 0..40 {
                    let query = ime_ipc_protocol::ContextRankRequestPayload {
                        ticket: result.context_rank_ticket,
                        context_epoch: 1,
                    };
                    let frame = Frame::new_with_minor(
                        options.protocol_minor,
                        MessageKind::ContextRankRequest,
                        query.encode()?,
                        nonce,
                        request_id,
                        context_id,
                        generation_id,
                    )?;
                    client.write_frame(&frame, options.io_timeout)?;
                    let reply = client.read_frame(options.io_timeout)?;
                    check_reply(
                        &reply,
                        options.protocol_minor,
                        MessageKind::ContextRankResponse,
                        nonce,
                        request_id,
                        context_id,
                        generation_id,
                    )?;
                    request_id += 1;
                    let preview =
                        ime_ipc_protocol::ContextRankResponsePayload::decode(&reply.payload)?;
                    if preview.result.engine_generation_id != generation
                        || preview.result.context_rank_ticket != result.context_rank_ticket
                    {
                        return Err("batch preview generation/ticket mismatch".into());
                    }
                    row["context_status"] = json!(format!("{:?}", preview.status).to_lowercase());
                    if preview.status == ime_ipc_protocol::ContextRankStatus::Ready {
                        row["context"] = candidates(&preview.result.candidates);
                        row["context_wait_us"] =
                            json!(preview_started.elapsed().as_micros() as u64);
                        break;
                    }
                    if preview.status != ime_ipc_protocol::ContextRankStatus::Pending {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
        serde_json::to_writer(&mut out, &row)?;
        writeln!(out)?;
        out.flush()?;
        count += 1;
        if count % 100 == 0 {
            eprintln!("batch completed={count}");
        }
    }
    println!("batch completed={count} generation={}", hex(generation));
    Ok(())
}

fn check_reply(
    reply: &Frame,
    protocol_minor: u16,
    kind: MessageKind,
    nonce: u64,
    request: u64,
    context: u64,
    generation: u64,
) -> Result<(), Box<dyn Error>> {
    if reply.header.kind != kind
        || reply.header.protocol_minor != protocol_minor
        || reply.header.session_nonce != nonce
        || reply.header.request_id != request
        || reply.header.context_id != context
        || reply.header.generation != generation
    {
        return Err("batch reply identity mismatch".into());
    }
    Ok(())
}
