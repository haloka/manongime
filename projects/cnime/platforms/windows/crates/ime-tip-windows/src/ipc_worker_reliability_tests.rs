use super::*;
use ime_ipc_protocol::{DecodeCandidatePayload, DecodeCorrectionKind, DecodeResolutionKind};
use ime_ipc_windows::PipeServer;

const WAIT: Duration = Duration::from_secs(2);

pub(crate) fn start_delayed_fixture(
    scope: &str,
    delay: Duration,
) -> (thread::JoinHandle<()>, Arc<Mutex<Vec<String>>>) {
    let mut data = PipeServer::create_scoped_current_user(scope).unwrap();
    let received = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&received);
    let thread = thread::spawn(move || {
        let (minor, nonce) = hello(&mut data, CAPABILITY_HEALTH | CAPABILITY_DECODE);
        loop {
            let Ok(frame) = data.read_frame(WAIT) else {
                break;
            };
            if frame.header.kind == MessageKind::Health {
                data.write_frame(
                    &Frame::new_with_minor(
                        minor,
                        MessageKind::HealthAck,
                        frame.payload.clone(),
                        nonce,
                        frame.header.request_id,
                        frame.header.context_id,
                        frame.header.generation,
                    )
                    .unwrap(),
                    WAIT,
                )
                .unwrap();
                continue;
            }
            assert_eq!(frame.header.kind, MessageKind::DecodeRequest);
            let request = DecodeRequestPayload::decode(&frame.payload).unwrap();
            observed.lock().unwrap().push(request.raw_pinyin.clone());
            thread::sleep(delay);
            let response = DecodeResponsePayload {
                rerank_preview: None,
                context_rank_ticket: 0,
                status: DecodeStatus::Ready,
                resolution: DecodeResolutionKind::Decoded,
                correction: DecodeCorrectionKind::None,
                correction_start: 0,
                correction_end: 0,
                corrected_syllable: String::new(),
                context_epoch: request.context_epoch,
                elapsed_us: delay.as_micros() as u64,
                engine_generation_id: [7; 32],
                lexicon_schema: ime_ipc_protocol::LEXICON_SCHEMA_VERSION,
                decoder_schema: ime_ipc_protocol::DECODER_SCHEMA_VERSION,
                consumed_input_bytes: request.raw_pinyin.len() as u16,
                candidates: vec![DecodeCandidatePayload {
                    stable_id: 1,
                    text: "并更新网页数据".into(),
                    score: 1.0,
                    base_rank: 0,
                    consumed_input_bytes: request.raw_pinyin.len() as u16,
                }],
                candidate_subtitles: Vec::new(),
            };
            let response = Frame::new_with_minor(
                minor,
                MessageKind::DecodeResponse,
                response.encode_for_minor(minor).unwrap(),
                nonce,
                frame.header.request_id,
                frame.header.context_id,
                frame.header.generation,
            )
            .unwrap();
            if data.write_frame(&response, WAIT).is_err() {
                break;
            }
        }
    });
    (thread, received)
}

fn hello(server: &mut PipeServer, capabilities: u64) -> (u16, u64) {
    server.accept(WAIT).unwrap();
    let frame = server.read_frame(WAIT).unwrap();
    assert_eq!(frame.header.kind, MessageKind::Hello);
    let request = Hello::decode(&frame.payload).unwrap();
    let minor = frame.header.protocol_minor;
    let nonce = 19;
    let ack = HelloAck {
        status: 0,
        selected_minor: minor,
        max_frame_bytes: MAX_FRAME_BYTES as u32,
        capabilities: request.capabilities & capabilities,
        session_nonce: nonce,
        process_id: std::process::id(),
        session_id: server.endpoint().session_id,
        build_id: TIP_BUILD_ID,
        engine_generation_id: Some([7; 32]),
    };
    server
        .write_frame(
            &Frame::new_with_minor(
                minor,
                MessageKind::HelloAck,
                ack.encode_for_minor(minor).unwrap(),
                nonce,
                0,
                0,
                0,
            )
            .unwrap(),
            WAIT,
        )
        .unwrap();
    (minor, nonce)
}

// Real authenticated pipes and real TIP workers. A delayed management connection must not
// consume the foreground decode deadline or block the same-generation async fallback.
#[test]
fn blocked_control_handshake_does_not_starve_decode() {
    blocked_management_does_not_starve_decode(false);
}

#[test]
fn blocked_settings_handshake_does_not_starve_decode() {
    blocked_management_does_not_starve_decode(true);
}

fn blocked_management_does_not_starve_decode(settings: bool) {
    let scope = format!("control-starvation-{}-{settings}", std::process::id());
    let mut control = PipeServer::create_control_scoped_current_user(&scope).unwrap();
    let (control_entered_tx, control_entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let control_thread = thread::spawn(move || {
        control.accept(WAIT).unwrap();
        let request = control.read_frame(WAIT).unwrap();
        assert_eq!(request.header.kind, MessageKind::Hello);
        control_entered_tx.send(()).unwrap();
        let _ = release_rx.recv_timeout(WAIT);
    });
    let data_thread = start_decode_fixture(&scope);
    let mut worker = TipIpcWorker::start_with_config(
        Arc::new(NoopNotifier),
        Arc::new(NoopObserver),
        WorkerConfig {
            endpoint_scope: Some(scope),
            ..WorkerConfig::default()
        },
    )
    .unwrap();
    // Establish the data session before adding the unrelated blocked control request.
    worker.try_send_health(1).unwrap();
    let until = Instant::now() + WAIT;
    loop {
        if let Some(result) = worker.take_results().pop() {
            assert!(matches!(
                result.status,
                WorkerResultStatus::HealthAck { .. }
            ));
            break;
        }
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    if settings {
        worker.input_config_client().try_refresh().unwrap();
    } else {
        worker
            .frontend_status_client()
            .try_report(
                FrontendStatusPayload {
                    flags: ime_ipc_protocol::FRONTEND_STATUS_FLAG_ACTIVE,
                    process_id: std::process::id(),
                    thread_id: 1,
                    session_id: 1,
                    revision: 1,
                    host_window: 0,
                },
                TypingCounters::default(),
            )
            .unwrap();
    }
    control_entered_rx.recv_timeout(WAIT).unwrap();
    let request = EngineDecodeRequest::product_foreground(
        ContextId(1),
        ContextEpoch(1),
        Generation(1),
        "zaijieshixia",
        "",
        "",
        None,
    )
    .unwrap();
    let outcome = worker.decode_foreground(&request);
    let _ = release_tx.send(());
    let stop = worker.stop();
    control_thread.join().unwrap();
    data_thread.join().unwrap();
    assert_eq!(stop.disposition, StopDisposition::Joined);
    let outcome = outcome.expect("a blocked status heartbeat must not consume the decode budget");
    assert_eq!(outcome.response.candidates[0].text, "再解释下");
    assert_eq!(outcome.response.consumed_input_bytes, 12);
    assert!(outcome.total_elapsed <= Duration::from_millis(16));
    eprintln!(
        "blocked_management settings={settings} decode_us={}",
        outcome.total_elapsed.as_micros()
    );
}

pub(crate) fn start_decode_fixture(scope: &str) -> thread::JoinHandle<()> {
    let mut data = PipeServer::create_scoped_current_user(scope).unwrap();
    thread::spawn(move || {
        let (minor, nonce) = hello(&mut data, CAPABILITY_HEALTH | CAPABILITY_DECODE);
        loop {
            let Ok(frame) = data.read_frame(WAIT) else {
                break;
            };
            let (kind, payload) = match frame.header.kind {
                MessageKind::Health => (MessageKind::HealthAck, frame.payload.clone()),
                MessageKind::DecodeRequest => {
                    let request = DecodeRequestPayload::decode(&frame.payload).unwrap();
                    assert_eq!(request.raw_pinyin, "zaijieshixia");
                    let response = DecodeResponsePayload {
                        rerank_preview: None,
                        context_rank_ticket: 0,
                        status: DecodeStatus::Ready,
                        resolution: DecodeResolutionKind::Decoded,
                        correction: DecodeCorrectionKind::None,
                        correction_start: 0,
                        correction_end: 0,
                        corrected_syllable: String::new(),
                        context_epoch: request.context_epoch,
                        elapsed_us: 100,
                        engine_generation_id: [7; 32],
                        lexicon_schema: ime_ipc_protocol::LEXICON_SCHEMA_VERSION,
                        decoder_schema: ime_ipc_protocol::DECODER_SCHEMA_VERSION,
                        consumed_input_bytes: 12,
                        candidates: vec![DecodeCandidatePayload {
                            stable_id: 1,
                            text: "再解释下".into(),
                            score: 1.0,
                            base_rank: 0,
                            consumed_input_bytes: 12,
                        }],
                        candidate_subtitles: Vec::new(),
                    };
                    (
                        MessageKind::DecodeResponse,
                        response.encode_for_minor(minor).unwrap(),
                    )
                }
                _ => panic!("unexpected data message: {:?}", frame.header.kind),
            };
            let response = Frame::new_with_minor(
                minor,
                kind,
                payload,
                nonce,
                frame.header.request_id,
                frame.header.context_id,
                frame.header.generation,
            )
            .unwrap();
            if data.write_frame(&response, WAIT).is_err() {
                break;
            }
        }
    })
}

#[test]
fn second_worker_inherits_hosted_candidate_ui_from_shared_connection_and_tracks_disconnect() {
    let scope = format!("shared-hosted-ui-{}", std::process::id());
    let mut data = PipeServer::create_scoped_current_user(&scope).unwrap();
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let data_thread = thread::spawn(move || {
        let (minor, nonce) = hello(
            &mut data,
            CAPABILITY_HEALTH | CAPABILITY_HOSTED_CANDIDATE_UI,
        );
        let frame = data.read_frame(WAIT).unwrap();
        assert_eq!(frame.header.kind, MessageKind::Health);
        let reply = Frame::new_with_minor(
            minor,
            MessageKind::HealthAck,
            frame.payload,
            nonce,
            frame.header.request_id,
            frame.header.context_id,
            frame.header.generation,
        )
        .unwrap();
        data.write_frame(&reply, WAIT).unwrap();
        let _ = release_rx.recv_timeout(WAIT);
        drop(data);
    });

    let config = WorkerConfig {
        endpoint_scope: Some(scope),
        ..WorkerConfig::default()
    };
    let mut worker1 =
        TipIpcWorker::start_with_config(Arc::new(NoopNotifier), Arc::new(NoopObserver), config.clone())
            .unwrap();
    worker1.try_send_health(1).unwrap();
    let until = Instant::now() + WAIT;
    loop {
        if let Some(result) = worker1.take_results().pop() {
            assert!(matches!(result.status, WorkerResultStatus::HealthAck { .. }));
            break;
        }
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    assert!(worker1.supports_hosted_candidate_ui());
    assert!(worker1.snapshot().connected);

    let mut worker2 =
        TipIpcWorker::start_with_config(Arc::new(NoopNotifier), Arc::new(NoopObserver), config)
            .unwrap();
    assert!(worker2.supports_hosted_candidate_ui());
    assert!(worker2.snapshot().connected);

    let stop1 = worker1.stop();
    assert_eq!(stop1.disposition, StopDisposition::Joined);
    assert!(!worker1.supports_hosted_candidate_ui());
    assert!(!worker1.snapshot().connected);
    assert!(worker2.supports_hosted_candidate_ui());
    assert!(worker2.snapshot().connected);

    let _ = release_tx.send(());
    data_thread.join().unwrap();

    worker2.try_send_health(2).unwrap();
    let until = Instant::now() + WAIT;
    loop {
        if let Some(result) = worker2.take_results().pop() {
            assert!(matches!(result.status, WorkerResultStatus::Failed(_)));
            break;
        }
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    assert!(!worker2.supports_hosted_candidate_ui());
    assert!(!worker2.snapshot().connected);

    let stop2 = worker2.stop();
    assert_eq!(stop2.disposition, StopDisposition::Joined);
}
