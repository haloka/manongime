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
        "ceshishuoming",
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
                    assert_eq!(request.raw_pinyin, "ceshishuoming");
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

fn sample_visible_candidate_ui_payload() -> CandidateUiUpdatePayload {
    CandidateUiUpdatePayload {
        frontend_session_id: 1,
        thread_id: 2,
        context_id: 3,
        context_epoch: 4,
        generation: 5,
        revision: 6,
        phase: CandidateUiPhase::Show,
        host_hwnd: 0,
        anchor_rect: [10, 20, 12, 40],
        prediction_mode: false,
        highlight_selection: true,
        has_prev_page: false,
        has_next_page: false,
        selected_row: Some(0),
        waiting_hint: ime_ipc_protocol::CandidateUiWaitingHint::None,
        preedit: "ni".into(),
        rows: vec![ime_ipc_protocol::CandidateUiRowPayload {
            number: 1,
            candidate_id: 1,
            partial: false,
            text: "你".into(),
            annotation: None,
            subtitle: None,
        }],
        rerank_preview: None,
    }
}

#[test]
fn transient_deadline_on_live_session_preserves_hosted_ui_and_allows_immediate_reconnect() {
    let scope = format!("deadline-hosted-ui-{}", std::process::id());
    let mut server1 = PipeServer::create_scoped_current_user(&scope).unwrap();
    let mut server2 = PipeServer::create_additional_scoped_current_user(&scope).unwrap();
    let (ui_delivered_tx, ui_delivered_rx) = mpsc::sync_channel(1);

    let thread1 = thread::spawn(move || {
        let (minor, nonce) = hello(
            &mut server1,
            CAPABILITY_HEALTH | CAPABILITY_DECODE | CAPABILITY_HOSTED_CANDIDATE_UI,
        );
        let health = server1.read_frame(WAIT).unwrap();
        assert_eq!(health.header.kind, MessageKind::Health);
        server1
            .write_frame(
                &Frame::new_with_minor(
                    minor,
                    MessageKind::HealthAck,
                    health.payload,
                    nonce,
                    health.header.request_id,
                    health.header.context_id,
                    health.header.generation,
                )
                .unwrap(),
                WAIT,
            )
            .unwrap();
        // Stall the Decode response past the client's deadline so the client records a transient
        // OperationError::Deadline on a previously live session.
        let decode = server1.read_frame(WAIT).unwrap();
        assert_eq!(decode.header.kind, MessageKind::DecodeRequest);
        thread::sleep(Duration::from_millis(120));
        drop(server1);
    });

    let thread2 = thread::spawn(move || {
        let (minor, nonce) = hello(
            &mut server2,
            CAPABILITY_HEALTH | CAPABILITY_DECODE | CAPABILITY_HOSTED_CANDIDATE_UI,
        );
        let update = server2.read_frame(WAIT).unwrap();
        assert_eq!(update.header.kind, MessageKind::CandidateUiUpdate);
        let ack = CandidateUiAckPayload { accepted: true }.encode();
        server2
            .write_frame(
                &Frame::new_with_minor(
                    minor,
                    MessageKind::CandidateUiAck,
                    ack,
                    nonce,
                    update.header.request_id,
                    update.header.context_id,
                    update.header.generation,
                )
                .unwrap(),
                WAIT,
            )
            .unwrap();
        let _ = ui_delivered_tx.send(());
        thread::sleep(Duration::from_millis(50));
        drop(server2);
    });

    let config = WorkerConfig {
        endpoint_scope: Some(scope),
        io_timeout: Duration::from_millis(35),
        ..WorkerConfig::default()
    };
    let mut worker =
        TipIpcWorker::start_with_config(Arc::new(NoopNotifier), Arc::new(NoopObserver), config)
            .unwrap();
    worker.try_send_health(1).unwrap();
    let until = Instant::now() + WAIT;
    loop {
        if let Some(result) = worker.take_results().pop() {
            assert!(matches!(result.status, WorkerResultStatus::HealthAck { .. }));
            break;
        }
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    assert!(worker.supports_hosted_candidate_ui());

    let request = EngineDecodeRequest::new(
        ContextId(1),
        ContextEpoch(1),
        Generation(1),
        "ni",
        "",
        "",
        None,
        30,
        5,
    )
    .unwrap();
    worker.try_send_decode(2, request).unwrap();
    let until = Instant::now() + WAIT;
    loop {
        if let Some(result) = worker.take_results().pop() {
            assert_eq!(
                result.status,
                WorkerResultStatus::Failed(WorkerFailure::DeadlineExpired)
            );
            break;
        }
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    // Transient Deadline on a live session must not drop hosted UI capability.
    assert!(worker.supports_hosted_candidate_ui());

    // Immediately sending a CandidateUiUpdate must reconnect cleanly on server2 and deliver.
    worker
        .try_send_candidate_ui_update(sample_visible_candidate_ui_payload())
        .unwrap();
    ui_delivered_rx
        .recv_timeout(WAIT)
        .expect("CandidateUiUpdate delivered after transient Deadline reconnect");
    assert!(worker.supports_hosted_candidate_ui());

    assert_eq!(worker.stop().disposition, StopDisposition::Joined);
    thread1.join().unwrap();
    thread2.join().unwrap();
}

#[test]
fn failed_visible_candidate_ui_update_clears_hosted_ui_and_notifies_ui_thread() {
    struct CountingNotifier {
        count: AtomicUsize,
    }
    impl ResultNotifier for CountingNotifier {
        fn notify(&self) {
            self.count.fetch_add(1, Ordering::AcqRel);
        }
    }

    let scope = format!("failed-candidate-ui-notify-{}", std::process::id());
    let mut server = PipeServer::create_scoped_current_user(&scope).unwrap();
    let server_thread = thread::spawn(move || {
        let (minor, nonce) = hello(
            &mut server,
            CAPABILITY_HEALTH | CAPABILITY_HOSTED_CANDIDATE_UI,
        );
        let health = server.read_frame(WAIT).unwrap();
        assert_eq!(health.header.kind, MessageKind::Health);
        server
            .write_frame(
                &Frame::new_with_minor(
                    minor,
                    MessageKind::HealthAck,
                    health.payload,
                    nonce,
                    health.header.request_id,
                    health.header.context_id,
                    health.header.generation,
                )
                .unwrap(),
                WAIT,
            )
            .unwrap();
        // Drop the pipe when the visible CandidateUiUpdate arrives without replying.
        let update = server.read_frame(WAIT).unwrap();
        assert_eq!(update.header.kind, MessageKind::CandidateUiUpdate);
        drop(server);
    });

    let notifier = Arc::new(CountingNotifier {
        count: AtomicUsize::new(0),
    });
    let config = WorkerConfig {
        endpoint_scope: Some(scope),
        ..WorkerConfig::default()
    };
    let mut worker = TipIpcWorker::start_with_config(
        notifier.clone(),
        Arc::new(NoopObserver),
        config,
    )
    .unwrap();
    worker.try_send_health(1).unwrap();
    let until = Instant::now() + WAIT;
    loop {
        if let Some(result) = worker.take_results().pop() {
            assert!(matches!(result.status, WorkerResultStatus::HealthAck { .. }));
            break;
        }
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    assert!(worker.supports_hosted_candidate_ui());
    let notifications_before = notifier.count.load(Ordering::Acquire);

    worker
        .try_send_candidate_ui_update(sample_visible_candidate_ui_payload())
        .unwrap();
    let until = Instant::now() + WAIT;
    while worker.supports_hosted_candidate_ui()
        || notifier.count.load(Ordering::Acquire) <= notifications_before
    {
        assert!(
            Instant::now() < until,
            "failed visible CandidateUiUpdate must clear hosted UI cap and wake UI thread"
        );
        thread::yield_now();
    }
    assert!(!worker.supports_hosted_candidate_ui());
    assert!(notifier.count.load(Ordering::Acquire) > notifications_before);

    assert_eq!(worker.stop().disposition, StopDisposition::Joined);
    server_thread.join().unwrap();
}
