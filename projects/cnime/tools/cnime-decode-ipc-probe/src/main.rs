#![forbid(unsafe_code)]

mod batch;

use std::error::Error;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cnime_eval::keystroke;
use ime_ipc_protocol::{
    CAPABILITY_CANDIDATE_FEEDBACK, CAPABILITY_DECODE, CAPABILITY_HEALTH, CandidateFeedbackOutcome,
    CandidateFeedbackRequestPayload, CandidateFeedbackResponsePayload, DecodeCorrectionKind,
    DecodeRequestPayload, DecodeResponsePayload, DecodeStatus, Frame, Hello, HelloAck,
    MAX_DECODE_CANDIDATES, MAX_FRAME_BYTES, MessageKind, PROTOCOL_MINOR,
};
use ime_ipc_windows::PipeClient;
use serde_json::json;

const PROBE_BUILD_ID: [u8; 16] = *b"CNIME-M071-DEC01";

fn main() {
    if let Err(error) = run() {
        eprintln!("cnime-decode-ipc-probe error: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let options = Options::parse(std::env::args().skip(1))?;
    let client = if options.production {
        PipeClient::connect_current_user(options.connect_timeout)?
    } else {
        PipeClient::connect_scoped_current_user(&options.endpoint_scope, options.connect_timeout)?
    };
    let endpoint = client.endpoint().clone();
    let hello = Hello {
        max_frame_bytes: MAX_FRAME_BYTES as u32,
        capabilities: CAPABILITY_HEALTH
            | CAPABILITY_DECODE
            | CAPABILITY_CANDIDATE_FEEDBACK
            | ime_ipc_protocol::CAPABILITY_CONTEXT_SESSION
            | ime_ipc_protocol::CAPABILITY_CONTEXT_RANK
            | ime_ipc_protocol::CAPABILITY_DOCUMENT_RIGHT_CONTEXT,
        process_id: std::process::id(),
        session_id: endpoint.session_id,
        build_id: PROBE_BUILD_ID,
    };
    let hello_frame = Frame::new_with_minor(
        options.protocol_minor,
        MessageKind::Hello,
        hello.encode()?.to_vec(),
        0,
        0,
        0,
        0,
    )?;
    client.write_frame(&hello_frame, options.io_timeout)?;
    let ack_frame = client.read_frame(options.io_timeout)?;
    if ack_frame.header.kind != MessageKind::HelloAck
        || ack_frame.header.protocol_minor != options.protocol_minor
        || ack_frame.header.request_id != 0
    {
        return Err("invalid Decode HelloAck frame".into());
    }
    let ack = HelloAck::decode_for_minor(&ack_frame.payload, options.protocol_minor)?;
    let generation = ack
        .engine_generation_id
        .ok_or("Decode host did not return an engine generation")?;
    if ack.status != 0
        || ack.selected_minor != options.protocol_minor
        || ack.session_nonce == 0
        || ack.session_nonce != ack_frame.header.session_nonce
        || ack.process_id != client.server().process_id
        || ack.session_id != endpoint.session_id
        || ack.capabilities & CAPABILITY_DECODE == 0
    {
        return Err("Decode capability negotiation failed".into());
    }
    // A Host built before docs/139 rejects a request that carries the text right of the caret.
    let document_right_context =
        ack.capabilities & ime_ipc_protocol::CAPABILITY_DOCUMENT_RIGHT_CONTEXT != 0;
    if !document_right_context && !options.document_right_context.is_empty() {
        return Err("the Decode host does not read the document text right of the caret".into());
    }

    let mut next_request_id = 1_u64;
    if !options.prior_snapshots.is_empty() {
        if ack.capabilities & ime_ipc_protocol::CAPABILITY_CONTEXT_SESSION == 0 {
            return Err("Decode host does not negotiate CAPABILITY_CONTEXT_SESSION".into());
        }
        for snap in &options.prior_snapshots {
            let payload = ime_ipc_protocol::ContextSnapshotPayload {
                context_epoch: snap.context_epoch,
                revision: snap.revision,
                source: snap.source,
                text: snap.text.clone(),
            };
            let frame = Frame::new_with_minor(
                options.protocol_minor,
                MessageKind::ContextSnapshotUpdate,
                payload.encode()?,
                ack.session_nonce,
                next_request_id,
                snap.context_id,
                0,
            )?;
            client.write_frame(&frame, options.io_timeout)?;
            next_request_id = next_request_id
                .checked_add(1)
                .ok_or("context snapshot request ID overflow")?;
        }
    }

    if let (Some(cases), Some(output)) = (&options.batch_cases, &options.batch_out) {
        return batch::run(
            &client,
            &options,
            ack.session_nonce,
            generation,
            document_right_context,
            cases,
            output,
        );
    }

    if let (Some(cases_path), Some(snapshots_out)) = (
        options.cases_path.as_deref(),
        options.snapshots_out.as_deref(),
    ) {
        return replay_keystroke_cases(
            &client,
            &options,
            ack.session_nonce,
            generation,
            cases_path,
            snapshots_out,
        );
    }

    let mut incremental_deadline_steps = 0_usize;
    if options.incremental {
        for end in 1..options.raw_pinyin.len() {
            let (_, _, deadline_exceeded) = invoke_decode(
                &client,
                &options,
                ack.session_nonce,
                DecodeInvocation {
                    request_id: next_request_id,
                    expected_engine_generation_id: Some(generation),
                    expected_status: None,
                    raw_pinyin: &options.raw_pinyin[..end],
                    context_id: options.context_id,
                    composition_generation: options.composition_generation,
                },
            )?;
            if deadline_exceeded {
                incremental_deadline_steps += 1;
            }
            next_request_id = next_request_id
                .checked_add(1)
                .ok_or("incremental Decode request ID overflow")?;
        }
    }

    let (first, first_roundtrip_us, first_deadline_exceeded) = invoke_decode(
        &client,
        &options,
        ack.session_nonce,
        DecodeInvocation {
            request_id: next_request_id,
            expected_engine_generation_id: Some(generation),
            expected_status: Some(DecodeStatus::Ready),
            raw_pinyin: &options.raw_pinyin,
            context_id: options.context_id,
            composition_generation: options.composition_generation,
        },
    )?;
    let selected_candidates = candidate_view(&first, &options.candidate_view)?;
    if first_deadline_exceeded && !options.allow_late && options.expected_candidate != "*" {
        return Err(format!(
            "initial Decode response exceeded the engine deadline: engine_elapsed_us={} roundtrip_us={first_roundtrip_us}",
            first.elapsed_us
        )
        .into());
    }
    next_request_id = next_request_id
        .checked_add(1)
        .ok_or("pinned Decode request ID overflow")?;
    if first.engine_generation_id != generation
        || first.context_epoch != options.context_epoch
        || selected_candidates.is_empty()
        || (options.expected_candidate != "*"
            && !selected_candidates
                .iter()
                .any(|candidate| candidate.text == options.expected_candidate))
    {
        return Err(
            "initial Decode response did not match the expected generation/candidate".into(),
        );
    }
    if options
        .expected_top_candidate
        .as_ref()
        .is_some_and(|expected| {
            selected_candidates
                .first()
                .is_none_or(|candidate| &candidate.text != expected)
        })
    {
        return Err(format!(
            "initial Decode top candidate was {:?}, expected {:?}",
            selected_candidates
                .first()
                .map(|candidate| candidate.text.as_str()),
            options.expected_top_candidate
        )
        .into());
    }
    if options
        .expected_correction
        .is_some_and(|expected| first.correction != expected)
    {
        return Err(format!(
            "initial Decode correction was {:?}, expected {:?}",
            first.correction, options.expected_correction
        )
        .into());
    }

    let mut context_preview = None;
    if options.context_preview {
        if first.context_rank_ticket == 0 {
            return Err("context model did not issue a preview ticket".into());
        }
        for _ in 0..40 {
            let query = ime_ipc_protocol::ContextRankRequestPayload {
                ticket: first.context_rank_ticket,
                context_epoch: first.context_epoch,
            };
            let frame = Frame::new_with_minor(
                options.protocol_minor,
                MessageKind::ContextRankRequest,
                query.encode()?,
                ack.session_nonce,
                next_request_id,
                options.context_id,
                options.composition_generation,
            )?;
            client.write_frame(&frame, options.io_timeout)?;
            let reply = client.read_frame(options.io_timeout)?;
            if reply.header.kind != MessageKind::ContextRankResponse
                || reply.header.session_nonce != ack.session_nonce
                || reply.header.request_id != next_request_id
                || reply.header.context_id != options.context_id
                || reply.header.generation != options.composition_generation
            {
                return Err("preview response identity mismatch".into());
            }
            next_request_id += 1;
            let preview = ime_ipc_protocol::ContextRankResponsePayload::decode(&reply.payload)?;
            if preview.result.engine_generation_id != generation
                || preview.result.context_rank_ticket != first.context_rank_ticket
            {
                return Err("preview result generation mismatch".into());
            }
            if preview.status == ime_ipc_protocol::ContextRankStatus::Ready {
                if preview
                    .result
                    .candidates
                    .windows(2)
                    .any(|pair| pair[0].score < pair[1].score)
                {
                    return Err("context model preview is not ordered by model score".into());
                }
                context_preview = Some(
                    json!({"status":"ready", "inference_us":preview.result.elapsed_us,
                    "candidates":preview.result.candidates.iter().zip(&preview.original_ranks).map(|(c, rank)|
                        json!({"text":c.text,"score":c.score,"original_rank":rank,"consumed_input_bytes":c.consumed_input_bytes})).collect::<Vec<_>>() }),
                );
                break;
            }
            if preview.status == ime_ipc_protocol::ContextRankStatus::Unavailable {
                return Err("context model preview unavailable".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if context_preview.is_none() {
            return Err("context preview did not finish".into());
        }
    }
    let (pinned, _, pinned_deadline_exceeded) = invoke_decode(
        &client,
        &options,
        ack.session_nonce,
        DecodeInvocation {
            request_id: next_request_id,
            expected_engine_generation_id: Some(generation),
            expected_status: Some(DecodeStatus::Ready),
            raw_pinyin: &options.raw_pinyin,
            context_id: options.context_id,
            composition_generation: options.composition_generation,
        },
    )?;
    if pinned_deadline_exceeded && !options.allow_late && options.expected_candidate != "*" {
        return Err("pinned Decode response exceeded the engine deadline".into());
    }
    if pinned.engine_generation_id != generation
        || candidate_view(&pinned, &options.candidate_view)? != selected_candidates
    {
        return Err("pinned Decode response changed inside one engine generation".into());
    }
    next_request_id = next_request_id
        .checked_add(1)
        .ok_or("unavailable Decode request ID overflow")?;

    let mut personalized_top = None;
    let mut feedback_outcome = None;
    let mut learning_deadline_exceeded = false;
    let mut learning_elapsed_us = None;
    if let Some(learn_candidate) = options.learn_candidate.as_deref() {
        if ack.capabilities & CAPABILITY_CANDIDATE_FEEDBACK == 0 {
            return Err("candidate feedback capability was not negotiated".into());
        }
        let selected = selected_candidates
            .iter()
            .find(|candidate| candidate.text == learn_candidate)
            .ok_or("learn candidate was not returned by Decode")?;
        // Match real TSF commits: their document action advances the decode generation.
        let feedback_generation = options
            .composition_generation
            .checked_add(1)
            .ok_or("feedback generation overflow")?;
        let feedback = Frame::new_with_minor(
            options.protocol_minor,
            MessageKind::CandidateFeedbackRequest,
            CandidateFeedbackRequestPayload {
                stable_id: selected.stable_id,
            }
            .encode()?
            .to_vec(),
            ack.session_nonce,
            next_request_id,
            options.context_id,
            feedback_generation,
        )?;
        client.write_frame(&feedback, options.io_timeout)?;
        let response = client.read_frame(options.io_timeout)?;
        if response.header.kind != MessageKind::CandidateFeedbackResponse
            || response.header.protocol_minor != options.protocol_minor
            || response.header.session_nonce != ack.session_nonce
            || response.header.request_id != next_request_id
            || response.header.context_id != options.context_id
            || response.header.generation != feedback_generation
        {
            return Err("invalid CandidateFeedbackResponse frame".into());
        }
        let outcome = CandidateFeedbackResponsePayload::decode(&response.payload)?.outcome;
        if outcome != CandidateFeedbackOutcome::Updated {
            return Err(format!("candidate feedback was not persisted: {outcome:?}").into());
        }
        feedback_outcome = Some(format!("{outcome:?}"));
        next_request_id = next_request_id
            .checked_add(1)
            .ok_or("personalized Decode request ID overflow")?;
        let (personalized, _, personalized_deadline_exceeded) = invoke_decode(
            &client,
            &options,
            ack.session_nonce,
            DecodeInvocation {
                request_id: next_request_id,
                expected_engine_generation_id: Some(generation),
                expected_status: Some(DecodeStatus::Ready),
                raw_pinyin: &options.raw_pinyin,
                context_id: options.context_id,
                composition_generation: options.composition_generation,
            },
        )?;
        learning_deadline_exceeded = personalized_deadline_exceeded;
        learning_elapsed_us = Some(personalized.elapsed_us);
        if personalized_deadline_exceeded && !options.allow_late {
            return Err("personalized Decode response exceeded the engine deadline".into());
        }
        personalized_top = personalized
            .candidates
            .first()
            .map(|candidate| candidate.text.clone());
        let expected_after = options.expected_after_learning.as_deref().unwrap_or(learn_candidate);
        if personalized_top.as_deref() != Some(expected_after) {
            return Err(format!(
                "unexpected candidate after learning: got {:?}, expected {expected_after:?}",
                personalized_top
            )
            .into());
        }
        next_request_id = next_request_id
            .checked_add(1)
            .ok_or("unavailable Decode request ID overflow")?;
    }

    let mut unavailable_generation = generation;
    unavailable_generation[0] ^= 0xFF;
    let (unavailable, _, unavailable_deadline_exceeded) = invoke_decode(
        &client,
        &options,
        ack.session_nonce,
        DecodeInvocation {
            request_id: next_request_id,
            expected_engine_generation_id: Some(unavailable_generation),
            expected_status: Some(DecodeStatus::GenerationUnavailable),
            raw_pinyin: &options.raw_pinyin,
            context_id: options.context_id,
            composition_generation: options.composition_generation,
        },
    )?;
    if unavailable_deadline_exceeded && !options.allow_late {
        return Err("unavailable Decode response exceeded the engine deadline".into());
    }
    if unavailable.engine_generation_id != generation || !unavailable.candidates.is_empty() {
        return Err(
            "GenerationUnavailable response changed generation or exposed candidates".into(),
        );
    }

    let cancel = Frame::new_with_minor(
        options.protocol_minor,
        MessageKind::Cancel,
        Vec::new(),
        ack.session_nonce,
        next_request_id
            .checked_add(1)
            .ok_or("cancel request ID overflow")?,
        0,
        0,
    )?;
    client.write_frame(&cancel, options.io_timeout)?;

    println!(
        "{}",
        serde_json::to_string(&json!({
            "schema": "cnime-m071-decode-probe-v1",
            "status": "passed",
            "latency_policy": if options.allow_late { "report-only" } else { "strict" },
            "latency_status": if first_deadline_exceeded || pinned_deadline_exceeded || learning_deadline_exceeded || incremental_deadline_steps>0 {"over-budget"} else {"within-budget"},
            "initial_deadline_exceeded": first_deadline_exceeded,
            "pinned_deadline_exceeded": pinned_deadline_exceeded,
            "learning_deadline_exceeded": learning_deadline_exceeded,
            "learning_elapsed_us": learning_elapsed_us,
            "incremental": options.incremental,
            "incremental_deadline_steps": incremental_deadline_steps,
            "protocol_minor": ack.selected_minor,
            "engine_generation": hex(generation),
            "input": options.raw_pinyin,
            "context_preview": context_preview,
            "candidate_view": options.candidate_view,
            "primary_top_candidate": first.candidates.first().map(|c| c.text.as_str()),
            "primary_candidates": first.candidates.iter().map(|c| json!({"text":c.text,"consumed_input_bytes":c.consumed_input_bytes})).collect::<Vec<_>>(),
            "rerank_preview": first.rerank_preview.as_ref().map(|preview| json!({
                "candidates": preview.candidates.iter().zip(&preview.primary_ranks).map(|(c,rank)| json!({
                    "text":c.text,"consumed_input_bytes":c.consumed_input_bytes,"score":c.score,"primary_rank":rank
                })).collect::<Vec<_>>()
            })),
            "expected_candidate": options.expected_candidate,
            "expected_top_candidate": options.expected_top_candidate,
            "learn_candidate": options.learn_candidate,
            "expected_after_learning": options.expected_after_learning,
            "feedback_outcome": feedback_outcome,
            "personalized_top_candidate": personalized_top,
            "top_candidate": selected_candidates.first().map(|candidate| candidate.text.as_str()),
            "candidate_count": selected_candidates.len(),
            "candidates": selected_candidates.iter().map(|candidate| json!({
                "text": candidate.text,
                "score": candidate.score,
                "consumed_input_bytes": candidate.consumed_input_bytes,
            })).collect::<Vec<_>>(),
            "consumed_input_bytes": first.consumed_input_bytes,
            "engine_elapsed_us": first.elapsed_us,
            "roundtrip_us": first_roundtrip_us,
            "resolution": format!("{:?}", first.resolution),
            "correction": format!("{:?}", first.correction),
            "corrected_syllable": first.corrected_syllable,
            "pinned_generation": pinned.engine_generation_id == generation,
            "generation_unavailable": unavailable.status == DecodeStatus::GenerationUnavailable,
        }))?
    );
    Ok(())
}

fn candidate_view<'a>(
    response: &'a DecodeResponsePayload,
    view: &str,
) -> Result<&'a [ime_ipc_protocol::DecodeCandidatePayload], Box<dyn Error>> {
    if view == "reranked" {
        Ok(response
            .rerank_preview
            .as_ref()
            .ok_or("reranked comparison is unavailable")?
            .candidates
            .as_slice())
    } else {
        Ok(response.candidates.as_slice())
    }
}

fn replay_keystroke_cases(
    client: &PipeClient,
    options: &Options,
    nonce: u64,
    generation: [u8; 32],
    cases_path: &Path,
    snapshots_out: &Path,
) -> Result<(), Box<dyn Error>> {
    let cases = keystroke::read_cases(cases_path)?;
    let mut output = String::from("case_id\tstep\tcomposition\tlatency_us\trank\tcandidate\n");
    let mut request_id = 1_u64;
    let mut snapshot_count = 0_usize;
    let mut deadline_cases = 0_usize;
    let mut deadline_output =
        String::from("case_id\tdeadline_exceeded\tmaximum_engine_elapsed_us\n");

    for (case_index, case) in cases.iter().enumerate() {
        let mut composition = String::new();
        let mut cursor = 0_usize;
        let context_id = u64::try_from(case_index + 1)?;
        let composition_generation = context_id;
        let mut case_deadline_exceeded = false;
        let mut maximum_engine_elapsed_us = 0_u64;

        for (step_index, action) in case.actions.iter().enumerate() {
            apply_action(&mut composition, &mut cursor, action)?;
            let step = step_index + 1;
            let (response, roundtrip_us) = if composition.is_empty() {
                (None, 0)
            } else {
                let (response, roundtrip_us, deadline_exceeded) = invoke_decode(
                    client,
                    options,
                    nonce,
                    DecodeInvocation {
                        request_id,
                        expected_engine_generation_id: Some(generation),
                        expected_status: None,
                        raw_pinyin: &composition,
                        context_id,
                        composition_generation,
                    },
                )?;
                case_deadline_exceeded |= deadline_exceeded;
                maximum_engine_elapsed_us = maximum_engine_elapsed_us.max(response.elapsed_us);
                if !matches!(
                    response.status,
                    DecodeStatus::Ready | DecodeStatus::NoCandidates
                ) {
                    return Err(format!(
                        "keystroke replay request {request_id} returned {:?}",
                        response.status
                    )
                    .into());
                }
                request_id = request_id
                    .checked_add(1)
                    .ok_or("keystroke replay request ID overflow")?;
                (Some(response), roundtrip_us)
            };

            validate_tsv_field(&case.case_id)?;
            validate_tsv_field(&composition)?;
            let candidates = response
                .as_ref()
                .map(|payload| payload.candidates.as_slice())
                .unwrap_or_default();
            if candidates.is_empty() {
                writeln!(
                    output,
                    "{}\t{}\t{}\t{}\t0\t",
                    case.case_id, step, composition, roundtrip_us
                )?;
            } else {
                for (rank, candidate) in candidates.iter().enumerate() {
                    validate_tsv_field(&candidate.text)?;
                    writeln!(
                        output,
                        "{}\t{}\t{}\t{}\t{}\t{}",
                        case.case_id,
                        step,
                        composition,
                        roundtrip_us,
                        rank + 1,
                        candidate.text
                    )?;
                }
            }
            snapshot_count += 1;
        }
        deadline_cases += usize::from(case_deadline_exceeded);
        writeln!(
            deadline_output,
            "{}\t{}\t{}",
            case.case_id,
            u8::from(case_deadline_exceeded),
            maximum_engine_elapsed_us
        )?;
    }

    if let Some(parent) = snapshots_out
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(snapshots_out, output)?;
    let deadlines_out = options
        .deadlines_out
        .as_deref()
        .ok_or("--deadlines-out is required with --cases")?;
    if let Some(parent) = deadlines_out
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(deadlines_out, deadline_output)?;
    println!(
        "{}",
        serde_json::to_string(&json!({
            "schema": "cnime-keystroke-ipc-replay-v1",
            "status": "passed",
            "protocol_minor": options.protocol_minor,
            "engine_generation": hex(generation),
            "case_count": cases.len(),
            "snapshot_count": snapshot_count,
            "snapshots_out": snapshots_out,
            "deadline_cases": deadline_cases,
            "deadlines_out": deadlines_out,
        }))?
    );
    Ok(())
}

fn apply_action(
    composition: &mut String,
    cursor: &mut usize,
    action: &str,
) -> Result<(), Box<dyn Error>> {
    match action {
        "<BS>" => {
            if *cursor > 0 {
                *cursor -= 1;
                composition.remove(*cursor);
            }
        }
        "<DEL>" => {
            if *cursor < composition.len() {
                composition.remove(*cursor);
            }
        }
        "<LEFT>" => *cursor = cursor.saturating_sub(1),
        "<RIGHT>" => *cursor = (*cursor + 1).min(composition.len()),
        "<HOME>" => *cursor = 0,
        "<END>" => *cursor = composition.len(),
        "<ESC>" => {
            composition.clear();
            *cursor = 0;
        }
        "<TAB>" | "<SPACE>" => {
            return Err(format!(
                "{action} is a selection action and is not supported inside replay input"
            )
            .into());
        }
        value if value.len() == 1 && value.is_ascii() => {
            composition.insert_str(*cursor, value);
            *cursor += 1;
        }
        _ => return Err(format!("unsupported replay action: {action}").into()),
    }
    Ok(())
}

fn validate_tsv_field(value: &str) -> Result<(), Box<dyn Error>> {
    if value.contains(['\t', '\r', '\n']) {
        return Err("candidate snapshot contains a TSV control character".into());
    }
    Ok(())
}

struct DecodeInvocation<'a> {
    request_id: u64,
    expected_engine_generation_id: Option<[u8; 32]>,
    expected_status: Option<DecodeStatus>,
    raw_pinyin: &'a str,
    context_id: u64,
    composition_generation: u64,
}

fn invoke_decode(
    client: &PipeClient,
    options: &Options,
    nonce: u64,
    invocation: DecodeInvocation<'_>,
) -> Result<(DecodeResponsePayload, u64, bool), Box<dyn Error>> {
    let request = DecodeRequestPayload {
        context_epoch: options.context_epoch,
        deadline_ms: 45,
        max_candidates: u8::try_from(MAX_DECODE_CANDIDATES)?,
        raw_pinyin: invocation.raw_pinyin.to_owned(),
        left_context: options.left_context.clone(),
        converted_prefix: String::new(),
        right_context: String::new(),
        document_right_context: options.document_right_context.clone(),
        expected_engine_generation_id: invocation.expected_engine_generation_id,
    };
    let frame = Frame::new_with_minor(
        options.protocol_minor,
        MessageKind::DecodeRequest,
        request.encode()?,
        nonce,
        invocation.request_id,
        invocation.context_id,
        invocation.composition_generation,
    )?;
    let started = Instant::now();
    client.write_frame(&frame, options.io_timeout)?;
    let response = client.read_frame(options.io_timeout)?;
    if started.elapsed() > options.result_timeout {
        return Err("Decode response exceeded the component deadline".into());
    }
    let roundtrip_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    if response.header.kind != MessageKind::DecodeResponse
        || response.header.protocol_minor != options.protocol_minor
        || response.header.session_nonce != nonce
        || response.header.request_id != invocation.request_id
        || response.header.context_id != invocation.context_id
        || response.header.generation != invocation.composition_generation
    {
        return Err(format!(
            "invalid DecodeResponse frame for request {}",
            invocation.request_id
        )
        .into());
    }
    let response = DecodeResponsePayload::decode(&response.payload)?;
    if invocation
        .expected_status
        .is_some_and(|expected| response.status != expected)
    {
        return Err(format!(
            "Decode request {} returned {:?}, expected {:?}",
            invocation.request_id, response.status, invocation.expected_status
        )
        .into());
    }
    let deadline_exceeded = response.status == DecodeStatus::Ready && response.elapsed_us > 45_000;
    Ok((response, roundtrip_us, deadline_exceeded))
}

fn hex(generation: [u8; 32]) -> String {
    generation
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect()
}

struct PriorSnapshot {
    context_id: u64,
    context_epoch: u64,
    revision: u64,
    source: ime_ipc_protocol::ContextSnapshotSource,
    text: String,
}

fn parse_prior_snapshots(raw: &str) -> Result<Vec<PriorSnapshot>, Box<dyn Error>> {
    let val: serde_json::Value = serde_json::from_str(raw)?;
    let arr = val
        .as_array()
        .ok_or("--prior-snapshots must be a JSON array")?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let context_id = item
            .get("context_id")
            .and_then(|v| v.as_u64())
            .unwrap_or(1);
        let context_epoch = item
            .get("context_epoch")
            .and_then(|v| v.as_u64())
            .unwrap_or(1);
        let revision = item
            .get("revision")
            .and_then(|v| v.as_u64())
            .unwrap_or(1);
        let source = match item.get("source").and_then(|v| v.as_str()) {
            None | Some("document") => ime_ipc_protocol::ContextSnapshotSource::DocumentSnapshot,
            Some("rolling") => ime_ipc_protocol::ContextSnapshotSource::RollingCommit,
            Some("suffix") => ime_ipc_protocol::ContextSnapshotSource::SuffixOnly,
            Some("unavailable") => ime_ipc_protocol::ContextSnapshotSource::Unavailable,
            Some("sensitive") => ime_ipc_protocol::ContextSnapshotSource::SensitiveBaseOnly,
            Some(other) => return Err(format!("unknown prior snapshot source: {other}").into()),
        };
        let text = item
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        out.push(PriorSnapshot {
            context_id,
            context_epoch,
            revision,
            source,
            text,
        });
    }
    Ok(out)
}

struct Options {
    production: bool,
    allow_late: bool,
    batch_cases: Option<PathBuf>,
    batch_out: Option<PathBuf>,
    candidate_view: String,
    context_preview: bool,
    endpoint_scope: String,
    raw_pinyin: String,
    expected_candidate: String,
    expected_top_candidate: Option<String>,
    learn_candidate: Option<String>,
    expected_after_learning: Option<String>,
    expected_correction: Option<DecodeCorrectionKind>,
    cases_path: Option<PathBuf>,
    snapshots_out: Option<PathBuf>,
    deadlines_out: Option<PathBuf>,
    left_context: String,
    /// Document text right of the caret, sent with every Decode request of the probe.
    document_right_context: String,
    prior_snapshots: Vec<PriorSnapshot>,
    protocol_minor: u16,
    context_id: u64,
    context_epoch: u64,
    composition_generation: u64,
    incremental: bool,
    connect_timeout: Duration,
    io_timeout: Duration,
    result_timeout: Duration,
}

impl Options {
    fn parse(mut arguments: impl Iterator<Item = String>) -> Result<Self, Box<dyn Error>> {
        let mut endpoint_scope = None;
        let mut options = Self {
            production: false,
            allow_late: false,
            batch_cases: None,
            batch_out: None,
            candidate_view: "primary".into(),
            context_preview: false,
            endpoint_scope: String::new(),
            raw_pinyin: "nihao".to_owned(),
            expected_candidate: "你好".to_owned(),
            expected_top_candidate: None,
            learn_candidate: None,
            expected_after_learning: None,
            expected_correction: None,
            cases_path: None,
            snapshots_out: None,
            deadlines_out: None,
            left_context: "欢迎使用".to_owned(),
            document_right_context: String::new(),
            prior_snapshots: Vec::new(),
            protocol_minor: PROTOCOL_MINOR,
            context_id: 1,
            context_epoch: 1,
            composition_generation: 1,
            incremental: false,
            connect_timeout: Duration::from_millis(500),
            io_timeout: Duration::from_millis(500),
            result_timeout: Duration::from_millis(1000),
        };
        while let Some(argument) = arguments.next() {
            let value = arguments
                .next()
                .ok_or_else(|| format!("missing value for {argument}"))?;
            match argument.as_str() {
                "--production" => options.production = value.parse()?,
                "--allow-late" => options.allow_late = value.parse()?,
                "--test-endpoint-scope" => endpoint_scope = Some(value),
                "--pinyin" => options.raw_pinyin = value,
                "--expected-candidate" => options.expected_candidate = value,
                "--expected-top-candidate" => options.expected_top_candidate = Some(value),
                "--learn-candidate" => options.learn_candidate = Some(value),
                "--expected-after-learning" => options.expected_after_learning = Some(value),
                "--expected-correction" => {
                    options.expected_correction = Some(match value.as_str() {
                        "none" => DecodeCorrectionKind::None,
                        "keyboard-neighbor" => DecodeCorrectionKind::KeyboardNeighbor,
                        "missing-letter" => DecodeCorrectionKind::MissingLetter,
                        "fuzzy-initial" => DecodeCorrectionKind::FuzzyInitial,
                        "fuzzy-final" => DecodeCorrectionKind::FuzzyFinal,
                        _ => return Err(format!("unknown correction kind: {value}").into()),
                    })
                }
                "--cases" => options.cases_path = Some(PathBuf::from(value)),
                "--batch-cases" => options.batch_cases = Some(PathBuf::from(value)),
                "--batch-out" => options.batch_out = Some(PathBuf::from(value)),
                "--snapshots-out" => options.snapshots_out = Some(PathBuf::from(value)),
                "--deadlines-out" => options.deadlines_out = Some(PathBuf::from(value)),
                "--left-context" => options.left_context = value,
                "--document-right-context" => options.document_right_context = value,
                "--prior-snapshots" => options.prior_snapshots = parse_prior_snapshots(&value)?,
                "--protocol-minor" => options.protocol_minor = value.parse()?,
                "--context-id" => options.context_id = value.parse()?,
                "--context-epoch" => options.context_epoch = value.parse()?,
                "--candidate-view" if matches!(value.as_str(), "primary" | "reranked") => {
                    options.candidate_view = value
                }
                "--context-preview" => options.context_preview = value.parse()?,
                "--connect-timeout-ms" => {
                    options.connect_timeout = Duration::from_millis(value.parse()?)
                }
                "--io-timeout-ms" => options.io_timeout = Duration::from_millis(value.parse()?),
                "--result-timeout-ms" => {
                    options.result_timeout = Duration::from_millis(value.parse()?)
                }
                "--incremental" => options.incremental = value.parse()?,
                _ => return Err(format!("unknown argument: {argument}").into()),
            }
        }
        if options.production && (endpoint_scope.is_some() || options.learn_candidate.is_some()) {
            return Err("production observation forbids a test scope or learning feedback".into());
        }
        if options.expected_after_learning.is_some() && options.learn_candidate.is_none() {
            return Err("expected-after-learning requires a learning operation".into());
        }
        if options.batch_cases.is_some() && options.learn_candidate.is_some() {
            return Err("learning must use an isolated single-case probe".into());
        }
        options.endpoint_scope = if options.production {
            String::new()
        } else {
            endpoint_scope.ok_or("--test-endpoint-scope is required for the component probe")?
        };
        if options.batch_cases.is_some() != options.batch_out.is_some()
            || (options.batch_cases.is_some() && options.cases_path.is_some())
        {
            return Err(
                "batch cases/output must be paired and cannot be mixed with keystroke cases".into(),
            );
        }
        if (!options.production && options.endpoint_scope.is_empty())
            || options.endpoint_scope.len() > 128
            || (options.cases_path.is_none()
                && (options.raw_pinyin.is_empty() || options.expected_candidate.is_empty()))
            || options.left_context.chars().count() > 128
            || options.document_right_context.chars().count()
                > ime_ipc_protocol::MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_CHARS
        {
            return Err("invalid Decode probe option".into());
        }
        if options.cases_path.is_some() != options.snapshots_out.is_some() {
            return Err("--cases and --snapshots-out must be provided together".into());
        }
        if options.cases_path.is_some() != options.deadlines_out.is_some() {
            return Err("--cases and --deadlines-out must be provided together".into());
        }
        Ok(options)
    }
}
