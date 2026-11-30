use super::*;
use cnime_ftrl::{FtrlConfig, Row, train};
use std::fs;
use std::time::Instant;

#[test]
fn configured_phrases_match_only_user_codes_with_stable_consumption() {
    let mut config = ime_preferences_windows::Configuration::default();
    for (code, text) in [
        ("mycode", "我的短语"),
        ("my code", "另一个短语"),
        ("other", "无关短语"),
    ] {
        config
            .preferences
            .phrases
            .push(ime_preferences_windows::Phrase {
                code: code.into(),
                text: text.into(),
            });
    }
    let values = configured_phrase_candidates("mycode", 9, &config);
    assert_eq!(values.len(), 2);
    assert_eq!(values[0].text, "我的短语");
    assert_eq!(values[1].text, "另一个短语");
    assert!(
        values
            .iter()
            .all(|v| v.consumed_input_bytes == 6 && v.stable_id != 0)
    );
    assert_eq!(
        configured_phrase_candidates("mycode", 1, &config)[0].stable_id,
        values[0].stable_id
    );
    for input in ["mycod", "mycodex", "Mycode", ""] {
        assert!(configured_phrase_candidates(input, 9, &config).is_empty());
    }
    assert!(configured_phrase_candidates("mycode", 0, &config).is_empty());
}

#[test]
fn staying_resident_is_judged_by_the_installed_memory() {
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;
    // 16 GB installed: Windows shows about 15.8 GiB, or 13.9 where graphics take 2 GB.
    assert!(enough_memory_to_stay_resident(
        Some(16 * GIB),
        16 * GIB - 243 * MIB
    ));
    assert!(enough_memory_to_stay_resident(
        Some(16 * GIB),
        13 * GIB + 900 * MIB
    ));
    assert!(enough_memory_to_stay_resident(
        Some(32 * GIB),
        32 * GIB - 243 * MIB
    ));
    assert!(!enough_memory_to_stay_resident(
        Some(12 * GIB),
        12 * GIB - 100 * MIB
    ));
    assert!(!enough_memory_to_stay_resident(
        Some(8 * GIB),
        8 * GIB - 200 * MIB
    ));
    // No usable firmware figure: the visible size, with 1 GiB allowed for what was kept back.
    assert!(enough_memory_to_stay_resident(None, 16 * GIB - 8 * MIB));
    assert!(!enough_memory_to_stay_resident(None, 14 * GIB));
    assert!(enough_memory_to_stay_resident(
        Some(4 * GIB),
        16 * GIB - 8 * MIB
    ));
    assert!(!enough_memory_to_stay_resident(Some(4 * GIB), 8 * GIB));
    assert!(enough_memory_to_stay_resident(None, u64::MAX));
}

fn connect_data_with_retry(scope: &str) -> PipeClient {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match connect_data_client(Some(scope), Duration::from_millis(50)) {
            Ok(client) => return client,
            Err(error) if Instant::now() < deadline => {
                let _ = error;
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("scoped data endpoint did not become ready: {error}"),
        }
    }
}

fn connect_control_with_retry(scope: &str) -> PipeClient {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match connect_control_client(Some(scope), Duration::from_millis(50)) {
            Ok(client) => return client,
            Err(error) if Instant::now() < deadline => {
                let _ = error;
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("scoped control endpoint did not become ready: {error}"),
        }
    }
}

fn handshake(client: &PipeClient, capabilities: u64) -> HelloAck {
    let hello = Hello {
        max_frame_bytes: MAX_FRAME_BYTES as u32,
        capabilities,
        process_id: std::process::id(),
        session_id: client.endpoint().session_id,
        build_id: HOST_BUILD_ID,
    };
    let frame = Frame::new(
        MessageKind::Hello,
        hello.encode().expect("encode Hello").to_vec(),
        0,
        0,
        0,
        0,
    )
    .expect("build Hello frame");
    client
        .write_frame(&frame, Duration::from_millis(500))
        .expect("write Hello");
    let response = client
        .read_frame(Duration::from_millis(500))
        .expect("read HelloAck");
    assert_eq!(response.header.kind, MessageKind::HelloAck);
    let ack = HelloAck::decode(&response.payload).expect("decode HelloAck");
    assert_eq!(ack.selected_minor, PROTOCOL_MINOR);
    ack
}

#[test]
fn expected_client_pid_is_optional_and_rejects_zero() {
    let defaults = Options::parse(std::iter::empty()).expect("default options");
    assert_eq!(defaults.expected_client_pid, None);
    assert!(defaults.model_paths.is_none());
    assert!(!defaults.persistent);
    assert!(!defaults.shutdown_existing);
    assert!(defaults.endpoint_scope.is_none());
    assert!(defaults.personalization_learning);
    assert!(defaults.daily_use_log.is_none());

    let selected = Options::parse(
        ["--expected-client-pid", "4242", "--persistent", "true"]
            .into_iter()
            .map(str::to_owned),
    )
    .expect("selected PID");
    assert_eq!(selected.expected_client_pid, Some(4242));
    assert!(selected.persistent);

    let experiment = Options::parse(
        [
            "--persistent",
            "true",
            "--user-data-store",
            "user.dpapi",
            "--daily-use-log",
            "observations.dpapi",
            "--personalization-learning",
            "false",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .expect("daily-use experiment");
    assert!(!experiment.personalization_learning);
    assert_eq!(
        experiment.daily_use_log,
        Some(PathBuf::from("observations.dpapi"))
    );
    assert!(
        Options::parse(
            ["--daily-use-report", "observations.dpapi"]
                .into_iter()
                .map(str::to_owned)
        )
        .is_ok()
    );
    let export = Options::parse(
        [
            "--daily-use-export",
            "observations.dpapi",
            "--daily-use-export-output",
            "structured.jsonl",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .expect("structured export");
    assert_eq!(
        export.daily_use_export_output,
        Some(PathBuf::from("structured.jsonl"))
    );
    assert!(
        Options::parse(
            ["--daily-use-export", "observations.dpapi"]
                .into_iter()
                .map(str::to_owned)
        )
        .is_err()
    );

    let shutdown = Options::parse(
        ["--shutdown-existing", "true"]
            .into_iter()
            .map(str::to_owned),
    )
    .expect("shutdown client");
    assert!(shutdown.shutdown_existing);
    assert!(
        Options::parse(
            ["--shutdown-existing", "true", "--persistent", "true"]
                .into_iter()
                .map(str::to_owned)
        )
        .is_err()
    );

    assert!(
        Options::parse(
            ["--expected-client-pid", "0"]
                .into_iter()
                .map(str::to_owned)
        )
        .is_err()
    );
    assert!(
        Options::parse(
            ["--runtime", "onnxruntime.dll"]
                .into_iter()
                .map(str::to_owned)
        )
        .is_err()
    );
}

#[test]
fn decode_capabilities_follow_their_introducing_minor() {
    let capabilities = CAPABILITY_HEALTH
        | CAPABILITY_RANK
        | CAPABILITY_DECODE
        | CAPABILITY_PARTIAL_DECODE_CANDIDATES
        | CAPABILITY_CANDIDATE_FEEDBACK
        | CAPABILITY_CONTEXT_SESSION;
    assert_eq!(
        capabilities_for_minor(capabilities, 0),
        CAPABILITY_HEALTH | CAPABILITY_RANK
    );
    assert_eq!(
        capabilities_for_minor(capabilities, 1),
        CAPABILITY_HEALTH | CAPABILITY_RANK | CAPABILITY_DECODE
    );
    assert_eq!(
        capabilities_for_minor(capabilities, 2),
        capabilities & !(CAPABILITY_CANDIDATE_FEEDBACK | CAPABILITY_CONTEXT_SESSION)
    );
    assert_eq!(
        capabilities_for_minor(capabilities, 3),
        capabilities & !CAPABILITY_CONTEXT_SESSION
    );
    assert_eq!(
        capabilities_for_minor(capabilities, 5),
        capabilities & !CAPABILITY_CONTEXT_SESSION
    );
    assert_eq!(capabilities_for_minor(capabilities, 6), capabilities);
}

fn product_selection_lexicon() -> Lexicon {
    let entries = [
        ("接下来", "jie xia lai", 10_000.0),
        ("截下来", "jie xia lai", 1_000.0),
        ("接", "jie", 900.0),
        ("解", "jie", 800.0),
        ("姐", "jie", 700.0),
        ("下", "xia", 600.0),
        ("来", "lai", 600.0),
        ("你", "ni", 900.0),
        ("尼", "ni", 800.0),
        ("你这", "ni zhe", 1_000.0),
        ("些", "xie", 600.0),
        ("洗", "xi", 500.0),
        ("饿", "e", 500.0),
        ("这", "zhe", 1_000.0),
        ("着", "zhe", 900.0),
        ("候选", "hou xuan", 1_000.0),
        ("后续", "hou xu", 900.0),
        ("按", "an", 500.0),
        ("鱼虾蟹", "yu xia xie", 10_000.0),
        ("鱼虾", "yu xia", 1_000.0),
        ("鱼", "yu", 900.0),
        ("余", "yu", 800.0),
        ("请", "qing", 1_200.0),
        ("轻", "qing", 800.0),
        ("改造", "gai zao", 2_000.0),
        ("请盖章", "qing gai zhang", 10_000.0),
        ("无", "wu", 900.0),
        ("五", "wu", 800.0),
        ("物", "wu", 700.0),
        ("武", "wu", 600.0),
        ("隐含", "yin han", 500.0),
        ("银行", "yin hang", 400.0),
        ("中国", "zhong guo", 500.0),
        ("人民银行", "ren min yin hang", 500.0),
        ("发布", "fa bu", 500.0),
        ("报告", "bao gao", 500.0),
        ("词", "ci", 500.0),
        ("我", "wo", 500.0),
        ("现金", "xian jin", 500.0),
        ("西安金", "xi an jin", 400.0),
        ("不同的", "bu tong de", 500_000.0),
        ("不通的", "bu tong de", 10_000.0),
        ("不同", "bu tong", 501_000.0),
        ("不通", "bu tong", 75_000.0),
        ("不", "bu", 900_000.0),
        ("部", "bu", 800_000.0),
        ("毛", "mao", 500_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode selection lexicon"))
        .expect("open selection lexicon")
}

#[test]
fn abbreviation_prefers_a_whole_entry_and_uses_a_real_prefix_fallback() {
    let separator = '\u{e000}';
    let entries = [
        (format!("中国{separator}zhong guo"), "z g", 10_000.0),
        (format!("中{separator}zhong"), "z", 900.0),
        (format!("国{separator}guo"), "g", 800.0),
        (format!("下周{separator}xia zhou"), "x z", 2_000.0),
        (format!("日本{separator}ri ben"), "r b", 1_800.0),
        (format!("放假{separator}fang jia"), "f j", 1_600.0),
        // The on-disk format also carries the ordinary full-pinyin segmentation table.
        ("你".to_owned(), "ni", 100.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term,
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon =
        Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode abbreviation lexicon"))
            .expect("open abbreviation lexicon");

    let whole = resolve_abbreviation(&lexicon, "zg")
        .expect("whole abbreviation lookup")
        .expect("whole abbreviation resolution");
    assert_eq!(whole.kind, CandidateResolutionKind::Decoded);
    assert_eq!(whole.candidates[0].term, "中国");
    assert_eq!(whole.candidates[0].pinyin, "zhong guo");

    let prefix = resolve_abbreviation(&lexicon, "xzrbfj")
        .expect("prefix abbreviation lookup")
        .expect("prefix abbreviation resolution");
    assert_eq!(prefix.kind, CandidateResolutionKind::Decoded);
    assert_eq!(prefix.consumed_input_bytes, 2);
    assert_eq!(prefix.candidates[0].term, "下周");
    assert_eq!(prefix.candidates[0].terms, ["下周"]);
}

#[test]
fn decode_immediate_context_reuses_only_current_epoch_cache() {
    let mut request = DecodeRequestPayload {
        context_epoch: 5,
        deadline_ms: 45,
        max_candidates: 8,
        raw_pinyin: "xuanyi".to_owned(),
        left_context: String::new(),
        converted_prefix: String::new(),
        right_context: String::new(),
        document_right_context: String::new(),
        expected_engine_generation_id: None,
    };
    let mut retained = ContextSessionView {
        context_epoch: 5,
        content_epoch: 5,
        revision: 6,
        source: ContextSnapshotSource::Unavailable,
        recent_text: "前面几百字最后是这个选项".to_owned(),
        immediate_suffix: "前面几百字最后是这个选项".to_owned(),
        topic_sketch: Vec::new(),
        reset_count: 0,
    };

    assert_eq!(
        decode_immediate_context(&request, Some(&retained)),
        "前面几百字最后是这个选项"
    );
    let current_context = decode_immediate_context(&request, Some(&retained));
    let current_features = ContextFeaturesV2::extract(current_context);
    let current = decode_context_diagnostics(
        &request,
        Some(&retained),
        current_context,
        &current_features,
    );
    assert_eq!(current.source, "snapshot-current");
    assert!(current.content_epoch_current);
    assert_eq!(current.model_suffix_chars, 8);
    assert_eq!(current.character_backoff_chars, 2);

    request.context_epoch = 6;
    request.left_context = "当前窗口".to_owned();
    retained.context_epoch = 6;
    assert_eq!(
        decode_immediate_context(&request, Some(&retained)),
        "当前窗口",
        "older retained input is weak inertia, not a cross-window sentence suffix"
    );
    let fallback_context = decode_immediate_context(&request, Some(&retained));
    let fallback_features = ContextFeaturesV2::extract(fallback_context);
    let fallback = decode_context_diagnostics(
        &request,
        Some(&retained),
        fallback_context,
        &fallback_features,
    );
    assert_eq!(fallback.source, "legacy-fallback-stale-snapshot");
    assert!(!fallback.content_epoch_current);
    assert_eq!(fallback.immediate_chars, 4);

    retained.source = ContextSnapshotSource::SensitiveBaseOnly;
    assert_eq!(decode_immediate_context(&request, Some(&retained)), "");
    let sensitive_features = ContextFeaturesV2::extract("");
    assert_eq!(
        decode_context_diagnostics(&request, Some(&retained), "", &sensitive_features).source,
        "sensitive-base-only"
    );
    assert_eq!(
        ContextFeaturesV2::extract("前句。默认的top1，").recent_clause_chars(),
        8
    );
}

#[test]
fn reported_geyin_word_built_from_its_parts_is_learned_and_offered() {
    let directory = std::env::temp_dir().join(format!(
        "cnime-composed-term-{}-{}",
        std::process::id(),
        random_session_nonce().expect("test nonce")
    ));
    let path = directory.join("user-data.dpapi");
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(
            &[
                ("隔音", "ge yin", 300.0),
                ("歌吟", "ge yin", 200.0),
                ("隔", "ge", 120.0),
                ("割", "ge", 60.0),
                ("音", "yin", 120.0),
                ("引", "yin", 90.0),
            ]
            .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight,
            }),
        )
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let generation = std::cell::Cell::new(20_u64);
    let decode =
        |personalization: &PersonalizationState, context_id: u64, raw: &str, prefix: &str| {
            generation.set(generation.get() + 1);
            let request = DecodeRequestPayload {
                context_epoch: 1,
                deadline_ms: 45,
                // Five rows: like the product engine, the decoder does not offer 割引 by itself.
                max_candidates: 5,
                raw_pinyin: raw.to_owned(),
                left_context: String::new(),
                converted_prefix: prefix.to_owned(),
                right_context: String::new(),
                document_right_context: String::new(),
                expected_engine_generation_id: None,
            };
            let frame = Frame::new(
                MessageKind::DecodeRequest,
                request.encode().expect("encode request"),
                7,
                1,
                context_id,
                generation.get(),
            )
            .expect("build request");
            let response = process_decode_request(
                &frame,
                7,
                PROTOCOL_MINOR,
                &lexicon,
                None,
                &mut IncrementalDecoder::default(),
                DecodeModels {
                    personalization: Some(personalization),
                    ..DecodeModels::empty([0xA6; 32])
                },
            )
            .expect("decode request");
            DecodeResponsePayload::decode(&response.payload)
                .expect("decode response")
                .candidates
                .into_iter()
                .map(|candidate| candidate.text)
                .collect::<Vec<_>>()
        };
    let select =
        |personalization: &PersonalizationState, context_id: u64, text: &str, pinyin: &str| {
            personalization.record_candidate_selection(
                7,
                context_id,
                generation.get(),
                ime_lexicon::stable_candidate_id(text, pinyin),
            )
        };
    let personalization =
        PersonalizationState::open_configured(&path, true, None).expect("open personalization");

    // A whole-input choice and a backspace into the prefix build nothing.
    assert!(decode(&personalization, 11, "geyin", "").contains(&"割".to_owned()));
    select(&personalization, 11, "歌吟", "ge yin");
    assert!(decode(&personalization, 11, "geyin", "").contains(&"割".to_owned()));
    select(&personalization, 11, "割", "ge");
    decode(&personalization, 11, "yin", "隔");
    select(&personalization, 11, "引", "yin");
    assert!(
        personalization
            .snapshot()
            .query("ge yin", 8, false)
            .unwrap()
            .is_empty()
    );

    // 割 then 引 in one composition: the word is learned on first use.
    let rank = |candidates: Vec<String>| candidates.iter().position(|text| text == "割引");
    let before = rank(decode(&personalization, 11, "geyin", ""));
    assert_eq!(
        select(&personalization, 11, "割", "ge"),
        CandidateFeedbackOutcome::UnknownCandidate,
        "a part alone is not learned"
    );
    decode(&personalization, 11, "yin", "割");
    assert_eq!(
        select(&personalization, 11, "引", "yin"),
        CandidateFeedbackOutcome::Updated
    );
    let learned = personalization
        .snapshot()
        .query("ge yin", 8, false)
        .unwrap();
    assert_eq!(learned.len(), 1);
    assert_eq!(learned[0].entry.text, "割引");
    let after = rank(decode(&personalization, 12, "geyin", ""));
    eprintln!("割引 rank before {before:?} after {after:?}");
    assert_eq!(before, None);
    assert!(after.is_some());

    // Another context's composition is not joined to this one.
    decode(&personalization, 13, "geyin", "");
    select(&personalization, 13, "隔", "ge");
    decode(&personalization, 14, "yin", "隔");
    select(&personalization, 14, "音", "yin");
    assert_eq!(personalization.snapshot().term_count(), 1);

    personalization.clear_learning().expect("clear learning");
    assert_eq!(rank(decode(&personalization, 15, "geyin", "")), before);
    drop(personalization);
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn reported_pian_ge_ren_xiang_is_built_from_a_prefix_word_after_an_exact_phrase() {
    let directory = std::env::temp_dir().join(format!(
        "cnime-prefix-word-{}-{}",
        std::process::id(),
        random_session_nonce().expect("test nonce")
    ));
    let path = directory.join("user-data.dpapi");
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(
            &[
                ("片", "pian", 900_000.0),
                ("偏", "pian", 600_000.0),
                ("骗", "pian", 500_000.0),
                ("个人想", "ge ren xiang", 300_000.0),
                ("个人", "ge ren", 2_000_000.0),
                ("各人", "ge ren", 100_000.0),
                ("个", "ge", 1_000_000.0),
                ("各", "ge", 500_000.0),
                ("人", "ren", 900_000.0),
                ("想", "xiang", 800_000.0),
                ("向", "xiang", 700_000.0),
            ]
            .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight,
            }),
        )
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let generation = std::cell::Cell::new(40_u64);
    let decode =
        |personalization: &PersonalizationState, context_id: u64, raw: &str, prefix: &str| {
            generation.set(generation.get() + 1);
            let request = DecodeRequestPayload {
                context_epoch: 1,
                deadline_ms: 45,
                max_candidates: 16,
                raw_pinyin: raw.to_owned(),
                left_context: String::new(),
                converted_prefix: prefix.to_owned(),
                right_context: String::new(),
                document_right_context: String::new(),
                expected_engine_generation_id: None,
            };
            let frame = Frame::new(
                MessageKind::DecodeRequest,
                request.encode().expect("encode request"),
                7,
                1,
                context_id,
                generation.get(),
            )
            .expect("build request");
            let response = process_decode_request(
                &frame,
                7,
                PROTOCOL_MINOR,
                &lexicon,
                None,
                &mut IncrementalDecoder::default(),
                DecodeModels {
                    personalization: Some(personalization),
                    ..DecodeModels::empty([0xA6; 32])
                },
            )
            .expect("decode request");
            DecodeResponsePayload::decode(&response.payload)
                .expect("decode response")
                .candidates
                .into_iter()
                .map(|candidate| (candidate.text, usize::from(candidate.consumed_input_bytes)))
                .collect::<Vec<_>>()
        };
    let select =
        |personalization: &PersonalizationState, context_id: u64, text: &str, pinyin: &str| {
            personalization.record_candidate_selection(
                7,
                context_id,
                generation.get(),
                ime_lexicon::stable_candidate_id(text, pinyin),
            )
        };
    let position = |rows: &[(String, usize)], text: &str, consumed: usize| {
        rows.iter()
            .position(|row| row.0 == text && row.1 == consumed)
    };
    let personalization =
        PersonalizationState::open_configured(&path, true, None).expect("open personalization");

    let first = decode(&personalization, 21, "piangerenxiang", "");
    assert!(position(&first, "偏", "pian".len()).is_some());
    select(&personalization, 21, "偏", "pian");
    // After 偏 the rest is the exact phrase 个人想; its prefix word 个人 comes before the characters.
    let rest = decode(&personalization, 21, "gerenxiang", "偏");
    assert_eq!(rest[0], ("个人想".to_owned(), "gerenxiang".len()));
    let word = position(&rest, "个人", "geren".len()).expect("prefix word 个人");
    let character = position(&rest, "个", "ge".len()).expect("single character 个");
    assert!(word < character && word < CANDIDATE_PAGE_SIZE, "{rest:?}");
    select(&personalization, 21, "个人", "ge ren");
    let last = decode(&personalization, 21, "xiang", "偏个人");
    assert!(position(&last, "向", "xiang".len()).is_some());
    assert_eq!(
        select(&personalization, 21, "向", "xiang"),
        CandidateFeedbackOutcome::Updated
    );

    // The three parts make one learned word, offered for the whole input the next time.
    let learned = personalization
        .snapshot()
        .query("pian ge ren xiang", 8, false)
        .unwrap();
    assert_eq!(learned.len(), 1);
    assert_eq!(learned[0].entry.text, "偏个人向");
    // The decoder has its own 偏|个人|向 path; the learned word keeps that path and comes first.
    let again = decode(&personalization, 22, "piangerenxiang", "");
    assert_eq!(
        position(&again, "偏个人向", "piangerenxiang".len()),
        Some(0),
        "{again:?}"
    );
    personalization.clear_learning().expect("clear learning");
    let cleared = decode(&personalization, 23, "piangerenxiang", "");
    assert_ne!(cleared[0].0, "偏个人向", "{cleared:?}");
    drop(personalization);
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn parts_read_as_typed_join_when_the_whole_input_was_corrected() {
    let directory = std::env::temp_dir().join(format!(
        "cnime-corrected-parts-{}-{}",
        std::process::id(),
        random_session_nonce().expect("test nonce")
    ));
    let path = directory.join("user-data.dpapi");
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(
            &[
                ("泪水", "lei shui", 900_000.0),
                ("了", "le", 300_000.0),
                ("乐", "le", 200_000.0),
                ("水", "shui", 500_000.0),
                ("睡", "shui", 400_000.0),
            ]
            .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight,
            }),
        )
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let generation = std::cell::Cell::new(60_u64);
    let decode =
        |personalization: &PersonalizationState, context_id: u64, raw: &str, prefix: &str| {
            generation.set(generation.get() + 1);
            let request = DecodeRequestPayload {
                context_epoch: 1,
                deadline_ms: 45,
                max_candidates: 16,
                raw_pinyin: raw.to_owned(),
                left_context: String::new(),
                converted_prefix: prefix.to_owned(),
                right_context: String::new(),
                document_right_context: String::new(),
                expected_engine_generation_id: None,
            };
            let frame = Frame::new(
                MessageKind::DecodeRequest,
                request.encode().expect("encode request"),
                7,
                1,
                context_id,
                generation.get(),
            )
            .expect("build request");
            let response = process_decode_request(
                &frame,
                7,
                PROTOCOL_MINOR,
                &lexicon,
                None,
                &mut IncrementalDecoder::default(),
                DecodeModels {
                    personalization: Some(personalization),
                    ..DecodeModels::empty([0xA6; 32])
                },
            )
            .expect("decode request");
            DecodeResponsePayload::decode(&response.payload).expect("decode response")
        };
    let select =
        |personalization: &PersonalizationState, context_id: u64, text: &str, pinyin: &str| {
            personalization.record_candidate_selection(
                7,
                context_id,
                generation.get(),
                ime_lexicon::stable_candidate_id(text, pinyin),
            )
        };
    let personalization =
        PersonalizationState::open_configured(&path, true, None).expect("open personalization");
    // The whole input is read as the corrected word 泪水; 了 is read exactly as typed.
    let whole = decode(&personalization, 31, "leshui", "");
    assert_eq!(whole.correction, DecodeCorrectionKind::MissingLetter);
    assert_eq!(whole.candidates[0].text, "泪水");
    assert!(
        whole
            .candidates
            .iter()
            .any(|row| row.text == "了" && usize::from(row.consumed_input_bytes) == "le".len())
    );
    select(&personalization, 31, "了", "le");
    decode(&personalization, 31, "shui", "了");
    assert_eq!(
        select(&personalization, 31, "睡", "shui"),
        CandidateFeedbackOutcome::Updated
    );
    let learned = personalization
        .snapshot()
        .query("le shui", 8, false)
        .unwrap();
    assert_eq!(learned.len(), 1);
    assert_eq!(learned[0].entry.text, "了睡");
    assert_eq!(
        decode(&personalization, 32, "leshui", "").candidates[0].text,
        "了睡"
    );
    drop(personalization);
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn repeated_global_candidate_selection_survives_host_restart() {
    let directory = std::env::temp_dir().join(format!(
        "cnime-personalization-product-{}-{}",
        std::process::id(),
        random_session_nonce().expect("test nonce")
    ));
    let path = directory.join("user-data.dpapi");
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&[
            ime_lexicon::SourceEntry {
                term: "不及".to_owned(),
                pinyin: "bu ji".to_owned(),
                weight: 300.0,
            },
            ime_lexicon::SourceEntry {
                term: "不急".to_owned(),
                pinyin: "bu ji".to_owned(),
                weight: 200.0,
            },
            ime_lexicon::SourceEntry {
                term: "不".to_owned(),
                pinyin: "bu".to_owned(),
                weight: 100.0,
            },
        ])
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let generation = [0xA5; 32];
    let request = DecodeRequestPayload {
        context_epoch: 1,
        deadline_ms: 45,
        max_candidates: 8,
        raw_pinyin: "buji".to_owned(),
        left_context: String::new(),
        converted_prefix: String::new(),
        right_context: String::new(),
        document_right_context: String::new(),
        expected_engine_generation_id: None,
    };
    let last_generation = std::cell::Cell::new(12_u64);
    let decode = |personalization: Option<&PersonalizationState>,
                  context: Option<&ContextSessionView>| {
        last_generation.set(last_generation.get() + 1);
        let frame = Frame::new(
            MessageKind::DecodeRequest,
            request.encode().expect("encode request"),
            7,
            1,
            11,
            last_generation.get(),
        )
        .expect("build request");
        let response = process_decode_request(
            &frame,
            7,
            PROTOCOL_MINOR,
            &lexicon,
            None,
            &mut IncrementalDecoder::default(),
            DecodeModels {
                personalization,
                context_session: context,
                ..DecodeModels::empty(generation)
            },
        )
        .expect("decode request");
        let decoded = DecodeResponsePayload::decode(&response.payload).expect("decode response");
        decoded.candidates[0].text.clone()
    };
    assert_eq!(decode(None, None), "不及");

    let personalization =
        PersonalizationState::open_configured(&path, true, None).expect("open personalization");
    let selected_id = ime_lexicon::stable_candidate_id("不急", "bu ji");
    assert_eq!(decode(Some(&personalization), None), "不及");
    assert_eq!(
        personalization.record_candidate_selection(
            7,
            11,
            last_generation.get(),
            ime_lexicon::stable_candidate_id("不及", "bu ji")
        ),
        CandidateFeedbackOutcome::SuppressedDisabled
    );
    assert_eq!(personalization.snapshot().learned_candidate_count(), 0);
    assert_eq!(decode(Some(&personalization), None), "不及");
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get(), u64::MAX),
        CandidateFeedbackOutcome::UnknownCandidate
    );
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get() + 10, selected_id),
        CandidateFeedbackOutcome::UnknownCandidate
    );
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get(), selected_id),
        CandidateFeedbackOutcome::Updated
    );
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get(), selected_id),
        CandidateFeedbackOutcome::UnknownCandidate,
        "duplicate feedback must not turn one selection into a global preference"
    );
    assert_eq!(
        decode(Some(&personalization), None),
        "不及",
        "one context-free choice must not become a global preference"
    );
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get(), selected_id),
        CandidateFeedbackOutcome::Updated
    );
    assert_eq!(decode(Some(&personalization), None), "不急");
    assert!(personalization.undo_learning().unwrap());
    assert!(!personalization.undo_learning().unwrap());
    assert_eq!(decode(Some(&personalization), None), "不及");
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get(), selected_id),
        CandidateFeedbackOutcome::Updated
    );
    assert_eq!(decode(Some(&personalization), None), "不急");

    let sensitive_context = ContextSessionView {
        context_epoch: 1,
        content_epoch: 1,
        revision: 1,
        source: ContextSnapshotSource::SensitiveBaseOnly,
        recent_text: String::new(),
        immediate_suffix: String::new(),
        topic_sketch: Vec::new(),
        reset_count: 0,
    };
    let observations_before_sensitive = personalization
        .recent_decodes
        .lock()
        .expect("recent decode lock")
        .len();
    assert_eq!(
        decode(Some(&personalization), Some(&sensitive_context)),
        "不及",
        "sensitive inputs must keep lexicon conversion without learned ranking"
    );
    assert_eq!(
        personalization
            .recent_decodes
            .lock()
            .expect("recent decode lock")
            .len(),
        observations_before_sensitive,
        "sensitive decodes must not enter the daily-use observation ledger"
    );
    drop(personalization);

    let reopened =
        PersonalizationState::open_configured(&path, true, None).expect("reopen personalization");
    assert_eq!(decode(Some(&reopened), None), "不急");
    reopened.clear_learning().unwrap();
    assert_eq!(
        reopened.record_candidate_selection(7, 11, last_generation.get(), selected_id),
        CandidateFeedbackOutcome::UnknownCandidate
    );
    assert_eq!(decode(Some(&reopened), None), "不及");
    drop(reopened);
    fs::remove_dir_all(directory).expect("remove test personalization directory");
}

#[test]
fn choices_count_kept_rows_where_they_compete_and_a_retyped_commit_is_taken_back() {
    let directory = std::env::temp_dir().join(format!(
        "cnime-personalization-retype-{}-{}",
        std::process::id(),
        random_session_nonce().expect("test nonce")
    ));
    let path = directory.join("user-data.dpapi");
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&[
            ime_lexicon::SourceEntry {
                term: "不及".to_owned(),
                pinyin: "bu ji".to_owned(),
                weight: 300.0,
            },
            ime_lexicon::SourceEntry {
                term: "不急".to_owned(),
                pinyin: "bu ji".to_owned(),
                weight: 200.0,
            },
        ])
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let generation = [0xA5; 32];
    let last_generation = std::cell::Cell::new(12_u64);
    let decode_in = |state: &PersonalizationState, context_id: u64, left_context: &str| {
        last_generation.set(last_generation.get() + 1);
        let request = DecodeRequestPayload {
            context_epoch: 1,
            deadline_ms: 45,
            max_candidates: 8,
            raw_pinyin: "buji".to_owned(),
            left_context: left_context.to_owned(),
            converted_prefix: String::new(),
            right_context: String::new(),
            document_right_context: String::new(),
            expected_engine_generation_id: None,
        };
        let frame = Frame::new(
            MessageKind::DecodeRequest,
            request.encode().expect("encode request"),
            7,
            1,
            context_id,
            last_generation.get(),
        )
        .expect("build request");
        let response = process_decode_request(
            &frame,
            7,
            PROTOCOL_MINOR,
            &lexicon,
            None,
            &mut IncrementalDecoder::default(),
            DecodeModels {
                personalization: Some(state),
                ..DecodeModels::empty(generation)
            },
        )
        .expect("decode request");
        DecodeResponsePayload::decode(&response.payload)
            .expect("decode response")
            .candidates[0]
            .text
            .clone()
    };
    let decode =
        |state: &PersonalizationState, left_context: &str| decode_in(state, 11, left_context);
    let urgent = ime_lexicon::stable_candidate_id("不急", "bu ji");
    let unable = ime_lexicon::stable_candidate_id("不及", "bu ji");
    let personalization =
        PersonalizationState::open_configured(&path, true, None).expect("open personalization");
    let count = |id: u64| {
        personalization.snapshot().candidate_choice_count(
            id,
            true,
            current_learning_time_bucket(),
            false,
        )
    };

    assert_eq!(decode(&personalization, "我们还"), "不及");
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get(), unable),
        CandidateFeedbackOutcome::SuppressedDisabled,
        "a kept first row counts only where the user's choices compete"
    );
    assert_eq!(decode(&personalization, "今天可以"), "不及");
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get(), urgent),
        CandidateFeedbackOutcome::Updated
    );
    assert_eq!(count(urgent), 1.0);
    assert_eq!(decode(&personalization, "明早再说"), "不及");
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get(), unable),
        CandidateFeedbackOutcome::Updated,
        "now that the user chose 不急 once, keeping 不及 is a choice too"
    );
    assert_eq!(count(unable), 1.0);

    // The same pinyin typed again after the same text: the user deleted the commit.
    assert_eq!(decode(&personalization, "明早再说"), "不及");
    let deadline = Instant::now() + Duration::from_secs(5);
    while count(unable) != 0.0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(count(unable), 0.0, "the retyped commit is taken back");
    assert_eq!(count(urgent), 1.0, "earlier commits stay learned");
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get(), urgent),
        CandidateFeedbackOutcome::Updated,
        "the retyped composition itself stays learnable"
    );
    assert_eq!(count(urgent), 2.0);
    assert_eq!(decode(&personalization, "她们还"), "不急");

    // A slip deleted together with what was typed after it: one retype takes both back.
    assert_eq!(decode(&personalization, "你先别"), "不急");
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get(), urgent),
        CandidateFeedbackOutcome::Updated
    );
    assert_eq!(decode(&personalization, "你先别不急"), "不急");
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get(), unable),
        CandidateFeedbackOutcome::Updated
    );
    assert_eq!((count(urgent), count(unable)), (3.0, 1.0));
    decode(&personalization, "你先别");
    // Writes are applied in order, so this reply comes after the retraction.
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get(), urgent),
        CandidateFeedbackOutcome::Updated
    );
    assert_eq!(
        (count(urgent), count(unable)),
        (3.0, 0.0),
        "both deleted commits are taken back, the retyped choice is learned"
    );

    // Learning in another field since the slip was not deleted with it: nothing is taken back.
    decode(&personalization, "改天吧");
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get(), unable),
        CandidateFeedbackOutcome::Updated
    );
    decode_in(&personalization, 12, "别处");
    assert_eq!(
        personalization.record_candidate_selection(7, 12, last_generation.get(), urgent),
        CandidateFeedbackOutcome::Updated
    );
    decode(&personalization, "改天吧");
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get(), unable),
        CandidateFeedbackOutcome::Updated
    );
    assert_eq!(
        (count(urgent), count(unable)),
        (4.0, 2.0),
        "learning elsewhere is kept"
    );

    // A mis-pick retyped at once is offered as before it, not first.
    assert_eq!(decode(&personalization, "等一下"), "不及");
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get(), urgent),
        CandidateFeedbackOutcome::Updated
    );
    assert_eq!(decode(&personalization, "等一下"), "不及");
    assert_eq!(
        personalization.record_candidate_selection(7, 11, last_generation.get(), unable),
        CandidateFeedbackOutcome::Updated
    );
    assert_eq!((count(urgent), count(unable)), (4.0, 3.0));
    drop(personalization);
    fs::remove_dir_all(directory).expect("remove test personalization directory");
}

#[test]
fn an_own_word_inside_a_longer_input_replaces_the_terms_that_read_it() {
    // docs/150: 连库 built for lianku was not offered in bulianku (不恋苦 first) or xianbulianku.
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(
            &[
                ("不", "bu", 900_000.0),
                ("部", "bu", 300_000.0),
                ("先不", "xian bu", 28_000.0),
                ("先", "xian", 500_000.0),
                ("链库", "lian ku", 7_000.0),
                ("连", "lian", 400_000.0),
                ("苦", "ku", 200_000.0),
                ("库", "ku", 100_000.0),
                ("其中", "qi zhong", 500_000.0),
                ("期中", "qi zhong", 40_000.0),
                ("有", "you", 900_000.0),
                ("你", "ni", 900_000.0),
                ("是", "shi", 3_000_000.0),
                ("时", "shi", 800_000.0),
                ("微商", "wei shang", 20_000.0),
                ("逆时", "ni shi", 5_000.0),
                ("照", "zhao", 300_000.0),
                ("哥", "ge", 200_000.0),
                ("说", "shuo", 900_000.0),
            ]
            .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight,
            }),
        )
        .unwrap(),
    )
    .unwrap();
    let mut user_data = UserData::default();
    for (text, pinyin) in [
        ("连库", "lian ku"),
        ("期中", "qi zhong"),
        ("你时", "ni shi"),
        ("钊哥", "zhao ge"),
    ] {
        user_data
            .add_explicit(ime_user_data::TermInput::new(text, pinyin))
            .unwrap();
    }
    let first = |raw: &str, mode: u8| {
        let mut resolution = IncrementalDecoder::default()
            .resolve_with_policy(&lexicon, raw, 16, DEFAULT_BEAM_WIDTH, TolerancePolicy::joint_v1())
            .unwrap()
            .unwrap();
        let mut own = merge_user_terms_into_resolution(&user_data, &mut resolution).unwrap();
        splice_own_terms_into_resolution(
            &lexicon,
            &user_data,
            raw,
            &mut resolution,
            &mut own,
            mode,
            &mut |_| None,
        )
        .unwrap();
        let first = &resolution.candidates[0];
        (first.term.clone(), first.terms.clone(), own.contains(&first.stable_id))
    };
    // Off, the word is only met where it is the whole input.
    assert_eq!(first("lianku", 0).0, "连库");
    assert_ne!(first("bulianku", 0).0, "不连库");
    for mode in 1..=4 {
        assert_eq!(
            first("bulianku", mode),
            ("不连库".to_owned(), vec!["不".to_owned(), "连库".to_owned()], true)
        );
        assert_eq!(first("xianbulianku", mode).0, "先不连库");
        // The whole input is the word itself: the lookup by reading already put it first.
        assert_eq!(first("lianku", mode).0, "连库");
    }
    // 期中 has a homophone of the homepage weight: modes 2 to 4 leave 其中 where the first reads it.
    assert_eq!(first("qizhongyou", 0).0, "其中有");
    assert_eq!(first("qizhongyou", 1).0, "期中有");
    for mode in 2..=4 {
        assert_eq!(first("qizhongyou", mode).0, "其中有");
    }
    // A two-syllable word over two characters the first reads apart: only where the dictionary has
    // no word of that reading (钊哥), not where it has one (你时 is not 你|是, there is 逆时).
    assert_eq!(first("nishiweishang", 0).0, "你是微商");
    assert_eq!(first("nishiweishang", 1).0, "你时微商");
    assert_eq!(first("nishiweishang", 4).0, "你是微商");
    assert_eq!(first("zhaogeshuo", 0).0, "照哥说");
    assert_eq!(first("zhaogeshuo", 4).0, "钊哥说");
    // Mode 5: the rest of the sentence comes from the pool path that reads best with the word in
    // place, here a scorer that prefers 部 to the first's 不.
    let mut resolution = IncrementalDecoder::default()
        .resolve_with_policy(
            &lexicon,
            "bulianku",
            16,
            DEFAULT_BEAM_WIDTH,
            TolerancePolicy::joint_v1(),
        )
        .unwrap()
        .unwrap();
    let mut own = merge_user_terms_into_resolution(&user_data, &mut resolution).unwrap();
    splice_own_terms_into_resolution(
        &lexicon,
        &user_data,
        "bulianku",
        &mut resolution,
        &mut own,
        5,
        &mut |text| Some(if text == "部连库" { 0.0 } else { -10.0 }),
    )
    .unwrap();
    assert_eq!(resolution.candidates[0].term, "部连库");
    assert!(own.contains(&resolution.candidates[0].stable_id));
}

#[test]
fn personal_terms_turn_a_composed_path_into_a_direct_whole_term() {
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&[
            ime_lexicon::SourceEntry {
                term: "星河".to_owned(),
                pinyin: "xing he".to_owned(),
                weight: 300.0,
            },
            ime_lexicon::SourceEntry {
                term: "编译".to_owned(),
                pinyin: "bian yi".to_owned(),
                weight: 300.0,
            },
        ])
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let mut resolution = IncrementalDecoder::default()
        .resolve_with_policy(
            &lexicon,
            "xinghebianyi",
            8,
            DEFAULT_BEAM_WIDTH,
            TolerancePolicy::joint_v1(),
        )
        .expect("decode")
        .expect("composed candidate");
    assert_eq!(resolution.candidates[0].terms, vec!["星河", "编译"]);

    let mut user_data = UserData::default();
    user_data
        .add_explicit(ime_user_data::TermInput::new("星河编译", "xing he bian yi"))
        .expect("add personal term");
    merge_user_terms_into_resolution(&user_data, &mut resolution).expect("merge personal terms");
    assert_eq!(resolution.candidates[0].term, "星河编译");
    assert_eq!(resolution.candidates[0].terms, vec!["星河编译"]);
}

#[test]
fn users_own_word_leads_a_decoded_list_over_a_sentence_frame() {
    let directory = std::env::temp_dir().join(format!(
        "cnime-own-word-{}-{}",
        std::process::id(),
        random_session_nonce().unwrap()
    ));
    let path = directory.join("user-data.dpapi");
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(
            &[
                ("好看", "hao kan", 500_000.0),
                ("的", "de", 3_000_000.0),
                ("地", "de", 400_000.0),
                ("好", "hao", 900_000.0),
                ("号", "hao", 300_000.0),
                ("看", "kan", 600_000.0),
                ("坎", "kan", 20_000.0),
            ]
            .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight,
            }),
        )
        .unwrap(),
    )
    .unwrap();
    let first = |personal: &PersonalizationState| {
        let payload = DecodeRequestPayload {
            context_epoch: 1,
            deadline_ms: 45,
            max_candidates: 16,
            raw_pinyin: "haokande".into(),
            left_context: String::new(),
            converted_prefix: String::new(),
            right_context: String::new(),
            document_right_context: String::new(),
            expected_engine_generation_id: None,
        };
        let frame = Frame::new(
            MessageKind::DecodeRequest,
            payload.encode().unwrap(),
            7,
            1,
            11,
            13,
        )
        .unwrap();
        let response = process_decode_request(
            &frame,
            7,
            PROTOCOL_MINOR,
            &lexicon,
            None,
            &mut IncrementalDecoder::default(),
            DecodeModels {
                personalization: Some(personal),
                ..DecodeModels::empty([1; 32])
            },
        )
        .unwrap();
        DecodeResponsePayload::decode(&response.payload)
            .unwrap()
            .candidates[0]
            .text
            .clone()
    };
    let empty = PersonalizationState::open_configured(&path, true, None).unwrap();
    // 好看|的 is the frame the decoded list prefers.
    assert_eq!(first(&empty), "好看的");
    drop(empty);
    UserDataStore::open(&path)
        .unwrap()
        .add_explicit(ime_user_data::TermInput::new("号坎地", "hao kan de"))
        .unwrap();
    let personal = PersonalizationState::open_configured(&path, true, None).unwrap();
    assert_eq!(first(&personal), "号坎地");
    drop(personal);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn disabled_learning_keeps_explicit_words_in_actual_primary_and_clear_preserves_them() {
    let directory = std::env::temp_dir().join(format!(
        "cnime-manual-{}-{}",
        std::process::id(),
        random_session_nonce().unwrap()
    ));
    let path = directory.join("user-data.dpapi");
    {
        let mut store = UserDataStore::open(&path).unwrap();
        store
            .add_explicit(ime_user_data::TermInput::new("不急", "bu ji"))
            .unwrap();
        store.record_candidate_selection(123, 1).unwrap();
    }
    let personal = PersonalizationState::open_configured(&path, false, None).unwrap();
    assert!(!personal.snapshot().learning_enabled());
    assert_eq!(personal.snapshot().learned_candidate_count(), 0);
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&[
            ime_lexicon::SourceEntry {
                term: "不及".into(),
                pinyin: "bu ji".into(),
                weight: 300.0,
            },
            ime_lexicon::SourceEntry {
                term: "不".into(),
                pinyin: "bu".into(),
                weight: 100.0,
            },
        ])
        .unwrap(),
    )
    .unwrap();
    let payload = DecodeRequestPayload {
        context_epoch: 1,
        deadline_ms: 45,
        max_candidates: 8,
        raw_pinyin: "buji".into(),
        left_context: String::new(),
        converted_prefix: String::new(),
        right_context: String::new(),
        document_right_context: String::new(),
        expected_engine_generation_id: None,
    };
    let frame = Frame::new(
        MessageKind::DecodeRequest,
        payload.encode().unwrap(),
        7,
        1,
        11,
        13,
    )
    .unwrap();
    for cleared in [false, true] {
        if cleared {
            personal.clear_learning().unwrap();
        }
        let response = process_decode_request(
            &frame,
            7,
            PROTOCOL_MINOR,
            &lexicon,
            None,
            &mut IncrementalDecoder::default(),
            DecodeModels {
                personalization: Some(&personal),
                ..DecodeModels::empty([1; 32])
            },
        )
        .unwrap();
        let decoded = DecodeResponsePayload::decode(&response.payload).unwrap();
        assert_eq!(decoded.candidates[0].text, "不急");
    }
    drop(personal);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn oversized_personal_readings_do_not_abort_base_decode_or_hide_valid_lookups() {
    let mut candidates = (17..26)
        .map(|n| product_candidate(&"啊".repeat(n), &vec!["a"; n].join(" "), 20.0, n))
        .collect::<Vec<_>>();
    candidates.push(product_candidate("你好", "ni hao", 10.0, 2));
    let mut resolution = CandidateResolution {
        consumed_input_bytes: 30,
        candidates,
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let before = resolution.candidates.clone();
    merge_user_terms_into_resolution(&UserData::default(), &mut resolution)
        .expect("unsupported optional personal reading must preserve base decode");
    assert_eq!(resolution.candidates, before);

    let mut user_data = UserData::default();
    user_data
        .add_explicit(ime_user_data::TermInput::new("拟好", "ni hao"))
        .unwrap();
    merge_user_terms_into_resolution(&user_data, &mut resolution).unwrap();
    assert!(
        resolution
            .candidates
            .iter()
            .any(|candidate| candidate.term == "拟好")
    );
    assert!(
        resolution.candidates.iter().any(|candidate| candidate
            .pinyin
            .split_ascii_whitespace()
            .count()
            == 25)
    );
}

#[test]
fn automatically_learned_words_do_not_rewrite_existing_system_word_paths() {
    let mut user = UserData::default();
    for context in ["工程项目", "日常说明", "正式记录"] {
        user.record_new_term_evidence(1, context, "甲乙", "jia yi", true, false);
    }
    assert_eq!(user.query("jia yi", 5, false).unwrap().len(), 1);
    let mut candidate = product_candidate("甲乙", "jia yi", 12.0, 0);
    candidate.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
    candidate.terms = vec!["甲".into(), "乙".into()];
    candidate.term_pinyin = vec!["jia".into(), "yi".into()];
    let before = candidate.clone();
    let mut resolution = CandidateResolution {
        candidates: vec![candidate],
        consumed_input_bytes: 5,
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_count: 0,
        correction_cost: 0,
    };
    let own = merge_user_terms_into_resolution(&user, &mut resolution).unwrap();
    // The path keeps its own words and only takes the learned preference (docs/116).
    assert_eq!(resolution.candidates.len(), 1);
    let merged = &resolution.candidates[0];
    assert_eq!(
        (&merged.term, &merged.terms, &merged.term_pinyin),
        (&before.term, &before.terms, &before.term_pinyin)
    );
    assert!(merged.weight > before.weight);
    assert_eq!(own, HashSet::from([before.stable_id]));
}

#[test]
fn empty_user_terms_preserve_mixed_scale_decoder_order() {
    let mut resolution = CandidateResolution {
        consumed_input_bytes: "jiexialai".len(),
        candidates: vec![
            {
                let mut candidate = product_candidate("接下来", "jie xia lai", 12.32, 2);
                candidate.terms = ["接下", "来"].into_iter().map(str::to_owned).collect();
                candidate.term_pinyin = ["jie xia", "lai"].into_iter().map(str::to_owned).collect();
                candidate
            },
            product_candidate("截下来", "jie xia lai", 1_180.0, 3),
        ],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    merge_user_terms_into_resolution(&UserData::default(), &mut resolution)
        .expect("merge empty user terms");
    assert_eq!(
        resolution
            .candidates
            .iter()
            .map(|candidate| candidate.term.as_str())
            .collect::<Vec<_>>(),
        ["接下来", "截下来"]
    );
}

#[test]
fn baseline_retains_a_trusted_placeholder_long_word_without_promoting_or_widening_it() {
    let source = [
        ("试验基地", "shi yan ji di", 5985.0),
        ("实验基地", "shi yan ji di", 1.0),
        ("试验基底", "shi yan ji di", 1.0),
        ("去年", "qu nian", 1000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&source).unwrap()).unwrap();
    let mut base = product_candidate("试验基地去年", "shi yan ji di qu nian", 30.0, 6);
    base.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
    base.terms = vec!["试验基地".into(), "去年".into()];
    base.term_pinyin = vec!["shi yan ji di".into(), "qu nian".into()];
    let raw = "shiyanjidiqunian";
    let resolution = CandidateResolution {
        candidates: vec![base],
        consumed_input_bytes: raw.len(),
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_count: 0,
        correction_cost: 0,
    };
    let result = baseline_product_candidates(&lexicon, raw, &resolution, 16, false).unwrap();
    assert_eq!(result[0].candidate.term, "试验基地去年");
    assert_eq!(result[1].candidate.term, "实验基地去年");
    assert_eq!(result[1].consumed_input_bytes, raw.len());
    assert!(
        !result
            .iter()
            .any(|row| row.candidate.term == "试验基底去年")
    );
}

#[test]
fn baseline_complete_boundary_protection_keeps_lexical_anchor_and_small_score_gap() {
    let source = [
        ("黑色", "hei se", 1000.0),
        ("神木", "shen mu", 1000.0),
        ("虽然", "sui ran", 1000.0),
        ("不能带", "bu neng dai", 1000.0),
        ("会员", "hui yuan", 1000.0),
        ("是", "shi", 1000.0),
        ("宇宙", "yu zhou", 1000.0),
        ("虽然不能", "sui ran bu neng", 1000.0),
        ("带回", "dai hui", 1000.0),
        ("原始", "yuan shi", 1000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&source).unwrap()).unwrap();
    let make = |terms: &[&str], readings: &[&str], score, coverage| {
        let mut candidate =
            product_candidate(&terms.concat(), &readings.join(" "), score, coverage);
        candidate.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
        candidate.terms = terms.iter().map(|s| s.to_string()).collect();
        candidate.term_pinyin = readings.iter().map(|s| s.to_string()).collect();
        candidate
    };
    let base = make(
        &["黑色", "神木", "虽然", "不能带", "会员", "是", "宇宙"],
        &[
            "hei se",
            "shen mu",
            "sui ran",
            "bu neng dai",
            "hui yuan",
            "shi",
            "yu zhou",
        ],
        65.6,
        13,
    );
    let alternative = make(
        &["黑色", "神木", "虽然不能", "带回", "原始", "宇宙"],
        &[
            "hei se",
            "shen mu",
            "sui ran bu neng",
            "dai hui",
            "yuan shi",
            "yu zhou",
        ],
        65.0,
        14,
    );
    let raw = "heiseshenmusuiranbunengdaihuiyuanshiyuzhou";
    let mut resolution = CandidateResolution {
        candidates: vec![base, alternative],
        consumed_input_bytes: raw.len(),
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_count: 0,
        correction_cost: 0,
    };
    let result = baseline_product_candidates(&lexicon, raw, &resolution, 16, false).unwrap();
    assert_eq!(result[0].candidate.term, "黑色神木虽然不能带回原始宇宙");
    resolution.candidates[1].weight = 60.0;
    let result = baseline_product_candidates(&lexicon, raw, &resolution, 16, false).unwrap();
    assert_eq!(result[0].candidate.term, "黑色神木虽然不能带会员是宇宙");

    // A second representation of the first surface merges into it before the swap, so the
    // decoder's index of the alternative is past the end of the merged list: it used to panic,
    // and now nothing is swapped (docs/132).
    resolution.candidates[1].weight = 65.0;
    let duplicate = make(
        &["黑色", "神木", "虽然", "不能带", "会员", "是", "宇", "宙"],
        &[
            "hei se",
            "shen mu",
            "sui ran",
            "bu neng dai",
            "hui yuan",
            "shi",
            "yu",
            "zhou",
        ],
        60.0,
        11,
    );
    resolution.candidates.insert(1, duplicate);
    let result = baseline_product_candidates(&lexicon, raw, &resolution, 16, false).unwrap();
    assert_eq!(result[0].candidate.term, "黑色神木虽然不能带会员是宇宙");
}

#[test]
fn non_top_selection_learns_a_persisted_contextual_residual_without_daily_logging() {
    let directory = std::env::temp_dir().join(format!(
        "cnime-contextual-personalization-{}-{}",
        std::process::id(),
        random_session_nonce().expect("test nonce")
    ));
    let path = directory.join("user-data.dpapi");
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&[
            ime_lexicon::SourceEntry {
                term: "冒".to_owned(),
                pinyin: "mao".to_owned(),
                weight: 300.0,
            },
            ime_lexicon::SourceEntry {
                term: "猫".to_owned(),
                pinyin: "mao".to_owned(),
                weight: 200.0,
            },
        ])
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let generation = [0xB6; 32];
    let request = DecodeRequestPayload {
        context_epoch: 1,
        deadline_ms: 45,
        max_candidates: 8,
        raw_pinyin: "mao".to_owned(),
        left_context: "不同的".to_owned(),
        converted_prefix: String::new(),
        right_context: String::new(),
        document_right_context: String::new(),
        expected_engine_generation_id: None,
    };
    let context = ContextSessionView {
        context_epoch: 1,
        content_epoch: 1,
        revision: 1,
        source: ime_ipc_protocol::ContextSnapshotSource::DocumentSnapshot,
        recent_text: "这里有不同的".to_owned(),
        immediate_suffix: "这里有不同的".to_owned(),
        topic_sketch: Vec::new(),
        reset_count: 0,
    };
    let personalization =
        PersonalizationState::open_configured(&path, true, None).expect("open personalization");
    let mut decoder = IncrementalDecoder::default();
    let frame = Frame::new(
        MessageKind::DecodeRequest,
        request.encode().expect("encode request"),
        7,
        1,
        11,
        13,
    )
    .expect("build request");
    let response = process_decode_request(
        &frame,
        7,
        PROTOCOL_MINOR,
        &lexicon,
        None,
        &mut decoder,
        DecodeModels {
            personalization: Some(&personalization),
            context_session: Some(&context),
            ..DecodeModels::empty(generation)
        },
    )
    .expect("decode request");
    let decoded = DecodeResponsePayload::decode(&response.payload).expect("decode response");
    assert_eq!(decoded.candidates[0].text, "冒");
    let selected_id = ime_lexicon::stable_candidate_id("猫", "mao");
    assert_eq!(
        personalization.record_candidate_selection(7, 11, 13, selected_id),
        CandidateFeedbackOutcome::Updated
    );
    assert!(personalization.snapshot().contextual_entry_count() > 0);
    drop(personalization);

    let reopened =
        PersonalizationState::open_configured(&path, true, None).expect("reopen personalization");
    assert!(reopened.snapshot().contextual_entry_count() > 0);
    drop(reopened);
    fs::remove_dir_all(directory).expect("remove test personalization directory");
}

#[test]
fn frozen_personalization_records_daily_non_top1_selection_without_learning() {
    let directory = std::env::temp_dir().join(format!(
        "cnime-daily-use-product-{}-{}",
        std::process::id(),
        random_session_nonce().expect("test nonce")
    ));
    let user_data = directory.join("user-data.dpapi");
    let observations = directory.join("daily-use.dpapi");
    let learned_id = ime_lexicon::stable_candidate_id("来", "lai");
    {
        let mut learned = UserDataStore::open(&user_data).expect("open learned snapshot");
        assert_eq!(
            learned
                .record_candidate_selection(learned_id, 1)
                .expect("persist learned preference"),
            LearningOutcome::Updated
        );
    }
    let personalization =
        PersonalizationState::open_configured(&user_data, false, Some(&observations))
            .expect("open frozen experiment");
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&[
            ime_lexicon::SourceEntry {
                term: "赖".to_owned(),
                pinyin: "lai".to_owned(),
                weight: 300.0,
            },
            ime_lexicon::SourceEntry {
                term: "来".to_owned(),
                pinyin: "lai".to_owned(),
                weight: 200.0,
            },
        ])
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let nonce = 71;
    let context_id = 81;
    let request = DecodeRequestPayload {
        context_epoch: 1,
        deadline_ms: 45,
        max_candidates: 8,
        raw_pinyin: "lai".to_owned(),
        left_context: "请".to_owned(),
        converted_prefix: String::new(),
        right_context: String::new(),
        document_right_context: String::new(),
        expected_engine_generation_id: None,
    };
    let frame = Frame::new(
        MessageKind::DecodeRequest,
        request.encode().expect("encode request"),
        nonce,
        1,
        context_id,
        3,
    )
    .expect("build decode request");
    let context_view = ContextSessionView {
        context_epoch: 1,
        content_epoch: 1,
        revision: 3,
        source: ime_ipc_protocol::ContextSnapshotSource::DocumentSnapshot,
        recent_text: "这是一篇讨论输入法上下文排序的文章，现在请".to_owned(),
        immediate_suffix: "这是一篇讨论输入法上下文排序的文章，现在请".to_owned(),
        topic_sketch: Vec::new(),
        reset_count: 0,
    };
    let response = process_decode_request(
        &frame,
        nonce,
        PROTOCOL_MINOR,
        &lexicon,
        None,
        &mut IncrementalDecoder::default(),
        DecodeModels {
            personalization: Some(&personalization),
            context_session: Some(&context_view),
            ..DecodeModels::empty([0xB7; 32])
        },
    )
    .expect("decode request");
    let decoded = DecodeResponsePayload::decode(&response.payload).expect("decode response");
    assert_eq!(decoded.candidates[0].text, "赖");
    let selected = decoded
        .candidates
        .iter()
        .find(|candidate| candidate.text == "来")
        .expect("second candidate");
    let feedback = Frame::new(
        MessageKind::CandidateFeedbackRequest,
        CandidateFeedbackRequestPayload {
            stable_id: selected.stable_id,
        }
        .encode()
        .expect("encode feedback")
        .to_vec(),
        nonce,
        2,
        context_id,
        4,
    )
    .expect("build feedback");
    let feedback_response =
        process_candidate_feedback_request(&feedback, nonce, PROTOCOL_MINOR, &personalization)
            .expect("record selection");
    let duplicate = Frame::new(
        MessageKind::CandidateFeedbackRequest,
        feedback.payload.clone(),
        nonce,
        3,
        context_id,
        4,
    )
    .unwrap();
    process_candidate_feedback_request(&duplicate, nonce, PROTOCOL_MINOR, &personalization)
        .expect("duplicate observation is ignored");
    assert_eq!(
        CandidateFeedbackResponsePayload::decode(&feedback_response.payload)
            .expect("decode feedback response")
            .outcome,
        CandidateFeedbackOutcome::SuppressedDisabled
    );
    drop(personalization);

    let records = daily_use_log::read_records(&observations).expect("read observations");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].raw_pinyin, "lai");
    assert_eq!(records[0].selected_text, "来");
    assert_eq!(records[0].selected_shown_rank, 2);
    assert!(records[0].composition_end_observed);
    assert_eq!(records[0].complete_candidate_count, 2);
    assert_eq!(records[0].selected_complete_rank, 2);
    assert!(records[0].needs_rerank());
    assert!(!records[0].personalization_learning_enabled);
    assert_eq!(records[0].document_context, context_view.recent_text);
    assert_eq!(records[0].recall_budget, ACTIVE_DECODER_RECALL_BUDGET);
    assert!(records[0].selected_generation_rank > 0);
    assert!(records[0].selected_in_top64);
    assert_eq!(records[0].selected_path_terms, ["来"]);
    assert_eq!(
        records[0].before_personalization_top1,
        records[0].shown_top1
    );
    fs::remove_dir_all(directory).expect("remove daily-use test directory");
}

fn product_candidate(term: &str, pinyin: &str, weight: f32, covered_syllables: usize) -> Candidate {
    let total_syllables = pinyin.split_ascii_whitespace().count();
    Candidate {
        stable_id: ime_lexicon::stable_candidate_id(term, pinyin),
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
        score_kind: ime_lexicon::CandidateScoreKind::LexiconFrequency,
        source_role: LexiconLayerRole::Trusted,
        lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
            covered_syllables,
            total_syllables,
        },
        terms: vec![term.into()],
        term_pinyin: vec![pinyin.into()],
    }
}

#[test]
fn middle_particle_fold_cannot_promote_a_loose_homophone_over_an_intact_word() {
    fn path(terms: &[&str], readings: &[&str], score: f32) -> Candidate {
        let mut candidate = product_candidate(&terms.concat(), &readings.join(" "), score, 6);
        candidate.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
        candidate.terms = terms.iter().map(|term| (*term).to_owned()).collect();
        candidate.term_pinyin = readings
            .iter()
            .map(|reading| (*reading).to_owned())
            .collect();
        candidate
    }
    let base = path(
        &["清理", "没用", "的", "文件"],
        &["qing li", "mei yong", "de", "wen jian"],
        31.376747,
    );
    let folded = path(
        &["清理", "美", "用的", "文件"],
        &["qing li", "mei", "yong de", "wen jian"],
        29.470703,
    );
    assert!(decoded_candidate_folds_particle_after_splitting_word(
        &folded, &base
    ));
    let same_text = path(
        &["清理", "没", "用的", "文件"],
        &["qing li", "mei", "yong de", "wen jian"],
        30.0,
    );
    assert!(!decoded_candidate_folds_particle_after_splitting_word(
        &same_text, &base
    ));
    let ordinary = path(
        &["清理", "没用", "的", "稳健"],
        &["qing li", "mei yong", "de", "wen jian"],
        29.5,
    );
    assert!(!decoded_candidate_folds_particle_after_splitting_word(
        &ordinary, &base
    ));
    let another_base = path(
        &["保留", "有用", "的", "资料"],
        &["bao liu", "you yong", "de", "zi liao"],
        30.0,
    );
    let another_fold = path(
        &["保留", "友", "用的", "资料"],
        &["bao liu", "you", "yong de", "zi liao"],
        28.0,
    );
    assert!(decoded_candidate_folds_particle_after_splitting_word(
        &another_fold,
        &another_base
    ));
    let natural_base = path(&["清晰", "说"], &["qing xi", "shuo"], 10.0);
    let natural_alternate = path(&["请", "细说"], &["qing", "xi shuo"], 9.0);
    assert!(!decoded_candidate_folds_particle_after_splitting_word(
        &natural_alternate,
        &natural_base
    ));
}

fn split_particle_boundary_regression_candidates() -> (Candidate, Candidate) {
    let mut productive = product_candidate("继续持股啊", "ji xu chi gu a", 15.341_022, 4);
    productive.terms = ["继续", "持股", "啊"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    productive.term_pinyin = ["ji xu", "chi gu", "a"]
        .into_iter()
        .map(str::to_owned)
        .collect();

    let mut complete = product_candidate("继续吃瓜", "ji xu chi gua", 14.335_152, 4);
    complete.terms = ["继续", "吃瓜"].into_iter().map(str::to_owned).collect();
    complete.term_pinyin = ["ji xu", "chi gua"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    (productive, complete)
}

fn split_particle_boundary_regression_lexicon() -> Lexicon {
    let entries = [
        ("继续", "ji xu", 500_000.0),
        ("持股", "chi gu", 400_000.0),
        ("吃瓜", "chi gua", 300_000.0),
        ("啊", "a", 2_000_000.0),
        ("继", "ji", 100_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    Lexicon::from_bytes(
        ime_lexicon::encode(&entries).expect("encode split-particle regression lexicon"),
    )
    .expect("open split-particle regression lexicon")
}

fn product_choice(
    term: &str,
    pinyin: &str,
    weight: f32,
    consumed_input_bytes: usize,
) -> ProductDecodeCandidate {
    ProductDecodeCandidate {
        candidate: product_candidate(
            term,
            pinyin,
            weight,
            pinyin.split_ascii_whitespace().count(),
        ),
        consumed_input_bytes,
    }
}

fn nextword_prediction(term: &str, span: u8, rank: usize, score: f64) -> ProductPrediction {
    ProductPrediction {
        term: term.to_owned(),
        span,
        rank,
        heuristic_score: score,
    }
}

#[test]
fn nextword_promotion_is_whole_only_gap_bounded_and_base_protected() {
    let whole = "buji".len();
    let candidates = vec![
        product_choice("不及", "bu ji", 100.0, whole),
        product_choice("不急", "bu ji", 80.0, whole),
        product_choice("不", "bu", 500.0, "bu".len()),
    ];
    assert_eq!(
        select_nextword_promotion_index(
            &[nextword_prediction("不急", 1, 1, 4.0)],
            CandidateResolutionKind::Exact,
            whole,
            &candidates,
        ),
        Some(1)
    );
    assert_eq!(
        select_nextword_promotion_index(
            &[
                nextword_prediction("不及", 1, 2, 3.5),
                nextword_prediction("不急", 1, 1, 4.0),
            ],
            CandidateResolutionKind::Exact,
            whole,
            &candidates,
        ),
        None,
        "one-rank noise must not dislodge a predicted base"
    );
    assert_eq!(
        select_nextword_promotion_index(
            &[
                nextword_prediction("不及", 1, 4, 2.0),
                nextword_prediction("不急", 1, 1, 4.0),
            ],
            CandidateResolutionKind::Exact,
            whole,
            &candidates,
        ),
        Some(1)
    );
    assert_eq!(
        select_nextword_promotion_index(
            &[nextword_prediction("不", 1, 1, 9.0)],
            CandidateResolutionKind::Exact,
            whole,
            &candidates,
        ),
        None,
        "prefix/single-character escape hatches never enter nextword reranking"
    );

    let distant = vec![
        product_choice("不及", "bu ji", 100.0, whole),
        product_choice("不急", "bu ji", 10.0, whole),
    ];
    assert_eq!(
        select_nextword_promotion_index(
            &[nextword_prediction("不急", 1, 1, 9.0)],
            CandidateResolutionKind::Exact,
            whole,
            &distant,
        ),
        None,
        "nextword evidence cannot rescue a lexically implausible candidate"
    );

    let mut associated = vec![
        product_choice("有时需要", "you shi xu yao", 100.0, "youshixuyao".len()),
        product_choice("优势需要", "you shi xu yao", 99.9, "youshixuyao".len()),
    ];
    associated[0].candidate.terms = vec!["有时".to_owned(), "需要".to_owned()];
    associated[1].candidate.terms = vec!["优势".to_owned(), "需要".to_owned()];
    assert_eq!(
        select_nextword_promotion_index(
            &[nextword_prediction("优势", 1, 1, 9.0)],
            CandidateResolutionKind::Exact,
            "youshixuyao".len(),
            &associated,
        ),
        Some(1),
        "a predicted leading word may rank an existing full-pinyin candidate"
    );
    assert_eq!(
        select_nextword_morphology_index(
            &[nextword_prediction("优点", 1, 16, 0.45)],
            CandidateResolutionKind::Exact,
            "youshixuyao".len(),
            &associated,
        ),
        Some(1),
        "same-length leading morphology is bounded to existing complete candidates"
    );
}

#[test]
fn product_decode_tiers_keep_real_wholes_then_raw_single_characters() {
    let lexicon = product_selection_lexicon();
    let mut word_salad = product_candidate("饥饿洗啊来", "ji e xi a lai", 100.0, 0);
    word_salad.terms = ["饥", "饿", "洗", "啊", "来"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    word_salad.term_pinyin = ["ji", "e", "xi", "a", "lai"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let exact = CandidateResolution {
        consumed_input_bytes: "jiexialai".len(),
        candidates: vec![
            product_candidate("接下来", "jie xia lai", 10_000.0, 3),
            product_candidate("截下来", "jie xia lai", 1_000.0, 3),
            word_salad,
        ],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let selected =
        product_decode_candidates(&lexicon, "jiexialai", &exact, 16).expect("exact tiers");
    assert_eq!(
        selected
            .iter()
            .map(|choice| choice.candidate.term.as_str())
            .collect::<Vec<_>>(),
        ["接下来", "截下来", "接", "解", "姐"]
    );
    assert!(
        selected[..2]
            .iter()
            .all(|choice| choice.consumed_input_bytes == "jiexialai".len())
    );
    assert!(
        selected[2..]
            .iter()
            .all(|choice| choice.consumed_input_bytes == "jie".len())
    );
}

#[test]
fn product_exact_tier_keeps_direct_candidates_from_competing_readings() {
    let lexicon = product_selection_lexicon();
    let mut composed = product_candidate("阴含啊", "yin han a", 999_999.0, 2);
    composed.terms = ["阴含", "啊"].into_iter().map(str::to_owned).collect();
    composed.term_pinyin = ["yin han", "a"].into_iter().map(str::to_owned).collect();
    let exact = CandidateResolution {
        consumed_input_bytes: "yinhan".len(),
        candidates: vec![
            product_candidate("隐含", "yin han", 48_395.0, 2),
            product_candidate("银行", "yin hang", 500_769.0, 2),
            composed,
        ],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected =
        product_decode_candidates(&lexicon, "yinhan", &exact, 16).expect("competing exact tiers");
    let terms = selected
        .iter()
        .map(|choice| choice.candidate.term.as_str())
        .collect::<Vec<_>>();
    assert_eq!(terms[0], "隐含");
    assert!(terms.contains(&"银行"));
    assert!(!terms.contains(&"阴含啊"));
}

#[test]
fn product_exact_tier_keeps_a_coherent_composed_decoder_winner() {
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&[
            ime_lexicon::SourceEntry {
                term: "分支时".to_owned(),
                pinyin: "fen zhi shi".to_owned(),
                weight: 5_330.0,
            },
            ime_lexicon::SourceEntry {
                term: "分治时".to_owned(),
                pinyin: "fen zhi shi".to_owned(),
                weight: 5_188.0,
            },
            ime_lexicon::SourceEntry {
                term: "分".to_owned(),
                pinyin: "fen".to_owned(),
                weight: 50_000.0,
            },
        ])
        .expect("encode composed exact lexicon"),
    )
    .expect("open composed exact lexicon");
    let mut composed = product_candidate("分支是", "fen zhi shi", 12.86, 2);
    composed.terms = ["分支", "是"].into_iter().map(str::to_owned).collect();
    composed.term_pinyin = ["fen zhi", "shi"].into_iter().map(str::to_owned).collect();
    let exact = CandidateResolution {
        consumed_input_bytes: "fenzhishi".len(),
        candidates: vec![
            product_candidate("分支时", "fen zhi shi", 5_330.0, 3),
            product_candidate("分治时", "fen zhi shi", 5_188.0, 3),
            composed,
        ],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected =
        product_decode_candidates(&lexicon, "fenzhishi", &exact, 16).expect("composed exact tiers");
    assert_eq!(selected[0].candidate.term, "分支是");
    assert_eq!(selected[0].candidate.terms, ["分支", "是"]);
    assert!(
        selected
            .iter()
            .any(|choice| choice.candidate.term == "分支时")
    );
}

#[test]
fn primary_exact_winner_with_independent_decoder_support_survives_frequency_floor() {
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&[
        ime_lexicon::SourceEntry { term: "你怎么来了".into(), pinyin: "ni zen me lai le".into(), weight: 4350.0 },
        ime_lexicon::SourceEntry { term: "你".into(), pinyin: "ni".into(), weight: 100_000.0 },
    ]).unwrap()).unwrap();
    let raw = "nizenmelaile";
    let direct = lexicon.query(raw, 1).unwrap().remove(0);
    let mut split = direct.clone();
    split.terms = ["你怎么", "来", "了"].map(str::to_owned).to_vec();
    split.term_pinyin = ["ni zen me", "lai", "le"].map(str::to_owned).to_vec();
    split.lexical_coverage.covered_syllables = 3;
    let mut support = direct.clone();
    support.weight = direct.base_log_score() as f32;
    support.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
    let mut alternative = product_candidate("你怎么赖了", "ni zen me lai le", 21.048386, 5);
    alternative.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
    alternative.terms = ["你怎么", "赖了"].map(str::to_owned).to_vec();
    alternative.term_pinyin = ["ni zen me", "lai le"].map(str::to_owned).to_vec();
    let resolution = CandidateResolution { kind: CandidateResolutionKind::Exact,
        consumed_input_bytes: raw.len(), candidates: vec![split, alternative, support],
        correction: None, correction_count: 0, correction_cost: 0 };
    let original = resolution.clone();
    let choices = baseline_product_candidates(&lexicon, raw, &resolution, 64, false).unwrap();
    assert_eq!(choices[0].candidate, direct);
    assert_eq!(choices[0].consumed_input_bytes, raw.len());
    assert_eq!(choices[1].candidate.term, "你怎么赖了");
    assert_eq!(resolution, original);
    for variant in ["missing-path", "weaker-path", "untrusted-path", "fragmented-path", "different-reading"] {
        let mut rejected = resolution.clone();
        match variant {
            "missing-path" => { rejected.candidates.pop(); },
            "weaker-path" => rejected.candidates[2].weight = 20.0,
            "untrusted-path" => rejected.candidates[2].source_role = LexiconLayerRole::RecallOnly,
            "fragmented-path" => {
                rejected.candidates[2].terms = rejected.candidates[0].terms.clone();
                rejected.candidates[2].term_pinyin = rejected.candidates[0].term_pinyin.clone();
                rejected.candidates[2].lexical_coverage.covered_syllables = 3;
            },
            "different-reading" => rejected.candidates[2].pinyin = "ni zen me lai la".into(),
            _ => unreachable!(),
        }
        // Before docs/149 these yielded to 你怎么赖了. A trusted entry of four syllables and more
        // that is the input's first entry now keeps the first without the support (rule B4); the
        // composition stays selectable. Shorter entries still need it (next test).
        let choices = baseline_product_candidates(&lexicon, raw, &rejected, 64, false).unwrap();
        assert_eq!(choices[0].candidate.term, "你怎么来了", "{variant}");
        assert!(
            choices.iter().any(|choice| choice.candidate.term == "你怎么赖了"),
            "{variant}"
        );
    }
}

#[test]
fn a_short_exact_winner_still_needs_independent_decoder_support() {
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&[
        ime_lexicon::SourceEntry { term: "你来了".into(), pinyin: "ni lai le".into(), weight: 4350.0 },
        ime_lexicon::SourceEntry { term: "你".into(), pinyin: "ni".into(), weight: 100_000.0 },
    ]).unwrap()).unwrap();
    let raw = "nilaile";
    let direct = lexicon.query(raw, 1).unwrap().remove(0);
    let mut split = direct.clone();
    split.terms = ["你", "来", "了"].map(str::to_owned).to_vec();
    split.term_pinyin = ["ni", "lai", "le"].map(str::to_owned).to_vec();
    split.lexical_coverage.covered_syllables = 0;
    let mut support = direct.clone();
    support.weight = direct.base_log_score() as f32;
    support.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
    // A word closed by a particle, the frame that lets a composition challenge a weak entry.
    let mut alternative = product_candidate("你赖了", "ni lai le", 11.0, 2);
    alternative.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
    alternative.terms = ["你赖", "了"].map(str::to_owned).to_vec();
    alternative.term_pinyin = ["ni lai", "le"].map(str::to_owned).to_vec();
    let resolution = CandidateResolution { kind: CandidateResolutionKind::Exact,
        consumed_input_bytes: raw.len(), candidates: vec![split, alternative, support],
        correction: None, correction_count: 0, correction_cost: 0 };
    let choices = baseline_product_candidates(&lexicon, raw, &resolution, 64, false).unwrap();
    assert_eq!(choices[0].candidate, direct);
    for variant in ["missing-path", "weaker-path", "untrusted-path"] {
        let mut rejected = resolution.clone();
        match variant {
            "missing-path" => { rejected.candidates.pop(); },
            "weaker-path" => rejected.candidates[2].weight = 10.0,
            "untrusted-path" => rejected.candidates[2].source_role = LexiconLayerRole::RecallOnly,
            _ => unreachable!(),
        }
        let choices = baseline_product_candidates(&lexicon, raw, &rejected, 64, false).unwrap();
        assert_eq!(choices[0].candidate.term, "你赖了", "{variant}");
    }
}

#[test]
fn product_exact_tier_prefers_trusted_composition_over_recall_only_decoder_whole() {
    let entries = [
        (
            "但选的",
            "dan xuan de",
            5_202.0,
            LexiconLayerRole::RecallOnly,
        ),
        ("单选", "dan xuan", 31_870.0, LexiconLayerRole::Trusted),
        ("但", "dan", 100_000.0, LexiconLayerRole::Trusted),
        ("的", "de", 100_000.0, LexiconLayerRole::Trusted),
    ]
    .into_iter()
    .map(
        |(term, pinyin, weight, role)| ime_lexicon::LayeredSourceEntry {
            entry: ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight,
            },
            role,
        },
    )
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode_layered(&entries).expect("encode layered exact lexicon"),
    )
    .expect("open layered exact lexicon");
    let direct = lexicon
        .query("danxuande", 1)
        .expect("query recall-only exact")
        .remove(0);
    let direct_stable_id = direct.stable_id;
    let mut composed = product_candidate("单选的", "dan xuan de", 12.528, 2);
    composed.lexical_coverage.total_syllables = 3;
    composed.terms = ["单选", "的"].into_iter().map(str::to_owned).collect();
    composed.term_pinyin = ["dan xuan", "de"].into_iter().map(str::to_owned).collect();
    let exact = CandidateResolution {
        consumed_input_bytes: "danxuande".len(),
        candidates: vec![direct, composed],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates_with_semantic_winner(
        &lexicon,
        "danxuande",
        &exact,
        16,
        None,
        Some(direct_stable_id),
        None,
    )
    .expect("recall-only exact tiers");
    assert_eq!(selected[0].candidate.term, "单选的");
    assert!(
        selected
            .iter()
            .any(|choice| choice.candidate.term == "但选的")
    );
}

#[test]
fn product_exact_tier_keeps_a_recall_whole_backed_by_a_complete_trusted_composition() {
    let entries = [
        (
            "没有提示",
            "mei you ti shi",
            5_836.0,
            LexiconLayerRole::RecallOnly,
        ),
        ("没", "mei", 100_000.0, LexiconLayerRole::Trusted),
    ]
    .into_iter()
    .map(
        |(term, pinyin, weight, role)| ime_lexicon::LayeredSourceEntry {
            entry: ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight,
            },
            role,
        },
    )
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode_layered(&entries).expect("encode composition-backed exact lexicon"),
    )
    .expect("open composition-backed exact lexicon");
    let direct = lexicon
        .query("meiyoutishi", 1)
        .expect("query composition-backed exact")
        .remove(0);
    let direct_stable_id = direct.stable_id;

    let mut noisy_suffix = product_candidate("没有题是", "mei you ti shi", 17.892, 3);
    noisy_suffix.terms = ["没有题", "是"].into_iter().map(str::to_owned).collect();
    noisy_suffix.term_pinyin = ["mei you ti", "shi"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut trusted_composition = product_candidate("没有提示", "mei you ti shi", 15.961, 4);
    trusted_composition.terms = ["没有", "提示"].into_iter().map(str::to_owned).collect();
    trusted_composition.term_pinyin = ["mei you", "ti shi"]
        .into_iter()
        .map(str::to_owned)
        .collect();

    let exact = CandidateResolution {
        consumed_input_bytes: "meiyoutishi".len(),
        candidates: vec![direct.clone(), noisy_suffix.clone(), trusted_composition],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let selected = product_decode_candidates_with_semantic_winner(
        &lexicon,
        "meiyoutishi",
        &exact,
        16,
        None,
        Some(direct_stable_id),
        None,
    )
    .expect("composition-backed exact tiers");
    assert_eq!(selected[0].candidate.term, "没有提示");

    let unsupported = CandidateResolution {
        candidates: vec![direct, noisy_suffix],
        ..exact
    };
    let selected = product_decode_candidates_with_semantic_winner(
        &lexicon,
        "meiyoutishi",
        &unsupported,
        16,
        None,
        Some(direct_stable_id),
        None,
    )
    .expect("unsupported recall-only exact tiers");
    assert_eq!(
        selected[0].candidate.term, "没有题是",
        "a weak direct whole still needs independent trusted composition support"
    );
}

#[test]
fn product_exact_tier_keeps_two_syllable_composed_recall_reachable() {
    let entries = [
        ("现对", "xian dui", 25_755.0),
        ("先对", "xian dui", 18_105.0),
        ("西安队", "xi an dui", 140.0),
        ("现", "xian", 900_000.0),
        ("先", "xian", 800_000.0),
        ("显", "xian", 700_000.0),
        ("线", "xian", 600_000.0),
        ("闲", "xian", 100_000.0),
        ("对", "dui", 1_000_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon =
        Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode composed recall lexicon"))
            .expect("open composed recall lexicon");
    let mut composed = product_candidate("闲对", "xian dui", 3.86, 0);
    composed.terms = ["闲", "对"].into_iter().map(str::to_owned).collect();
    composed.term_pinyin = ["xian", "dui"].into_iter().map(str::to_owned).collect();
    let mut exact = lexicon
        .query_or_decode_longest_prefix("xiandui", 16, DEFAULT_BEAM_WIDTH)
        .expect("resolve composed recall exact input")
        .expect("exact composed recall candidates");
    assert!(
        !exact
            .candidates
            .iter()
            .any(|candidate| candidate.term == "闲对"),
        "test fixture must not contain a fixed direct 闲对 entry"
    );
    exact.candidates.push(composed);

    let selected =
        product_decode_candidates(&lexicon, "xiandui", &exact, 16).expect("composed recall tiers");
    let terms = selected
        .iter()
        .map(|choice| choice.candidate.term.as_str())
        .collect::<Vec<_>>();
    assert_eq!(terms[0], "现对");
    assert!(
        terms.contains(&"闲对"),
        "two-syllable composed recall candidate should remain selectable"
    );
    assert_ne!(terms[0], "闲对");
}

#[test]
fn product_exact_tier_rejects_a_partially_covered_pseudoword_decoder_winner() {
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&[
            ime_lexicon::SourceEntry {
                term: "千叶县".to_owned(),
                pinyin: "qian ye xian".to_owned(),
                weight: 191.0,
            },
            ime_lexicon::SourceEntry {
                term: "千".to_owned(),
                pinyin: "qian".to_owned(),
                weight: 50_000.0,
            },
        ])
        .expect("encode low-frequency exact lexicon"),
    )
    .expect("open low-frequency exact lexicon");
    let mut pseudoword = product_candidate("前也先", "qian ye xian", 8.91, 2);
    pseudoword.terms = ["前", "也先"].into_iter().map(str::to_owned).collect();
    pseudoword.term_pinyin = ["qian", "ye xian"].into_iter().map(str::to_owned).collect();
    let protected_decoder_winner = pseudoword.stable_id;
    let exact = CandidateResolution {
        consumed_input_bytes: "qianyexian".len(),
        candidates: vec![
            pseudoword,
            product_candidate("千叶县", "qian ye xian", 191.0, 3),
        ],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates_with_semantic_winner(
        &lexicon,
        "qianyexian",
        &exact,
        16,
        None,
        Some(protected_decoder_winner),
        None,
    )
    .expect("partially covered pseudoword tiers");
    assert_eq!(selected[0].candidate.term, "千叶县");
    assert!(
        !selected
            .iter()
            .any(|choice| choice.candidate.term == "前也先")
    );
}

#[test]
fn product_exact_tier_preserves_a_qualified_decoder_scale_whole_winner() {
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode_layered(&[
            ime_lexicon::LayeredSourceEntry {
                entry: ime_lexicon::SourceEntry {
                    term: "有线鼠标".to_owned(),
                    pinyin: "you xian shu biao".to_owned(),
                    weight: 5_685.0,
                },
                role: LexiconLayerRole::RecallOnly,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: ime_lexicon::SourceEntry {
                    term: "有".to_owned(),
                    pinyin: "you".to_owned(),
                    weight: 50_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
        ])
        .expect("encode decoder-scale exact lexicon"),
    )
    .expect("open decoder-scale exact lexicon");
    let mut wired_split = product_candidate("有线鼠标", "you xian shu biao", 16.56, 4);
    wired_split.terms = ["有线", "鼠标"].into_iter().map(str::to_owned).collect();
    wired_split.term_pinyin = ["you xian", "shu biao"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut priority_mouse = product_candidate("优先鼠标", "you xian shu biao", 18.09, 4);
    priority_mouse.terms = ["优先", "鼠标"].into_iter().map(str::to_owned).collect();
    priority_mouse.term_pinyin = ["you xian", "shu biao"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut decoder_whole = product_candidate("有线鼠标", "you xian shu biao", 20.64, 4);
    decoder_whole.source_role = LexiconLayerRole::RecallOnly;
    let decoder_winner = decoder_whole.stable_id;
    let exact = CandidateResolution {
        consumed_input_bytes: "youxianshubiao".len(),
        candidates: vec![wired_split, priority_mouse, decoder_whole],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates_with_semantic_winner(
        &lexicon,
        "youxianshubiao",
        &exact,
        16,
        None,
        Some(decoder_winner),
        None,
    )
    .expect("decoder-scale exact tiers");
    assert_eq!(selected[0].candidate.term, "有线鼠标");
    assert_eq!(selected[0].candidate.terms, ["有线鼠标"]);
    assert_eq!(selected[1].candidate.term, "优先鼠标");
}

#[test]
fn product_exact_tier_compares_productive_suffixes_on_decoder_scale() {
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&[
            ime_lexicon::SourceEntry {
                term: "芳香的".to_owned(),
                pinyin: "fang xiang de".to_owned(),
                weight: 5_774.0,
            },
            ime_lexicon::SourceEntry {
                term: "方向的".to_owned(),
                pinyin: "fang xiang de".to_owned(),
                weight: 100.0,
            },
            ime_lexicon::SourceEntry {
                term: "方".to_owned(),
                pinyin: "fang".to_owned(),
                weight: 50_000.0,
            },
        ])
        .expect("encode suffix-scale lexicon"),
    )
    .expect("open suffix-scale lexicon");
    let mut aromatic = product_candidate("芳香的", "fang xiang de", 13.59, 2);
    aromatic.terms = ["芳香", "的"].into_iter().map(str::to_owned).collect();
    aromatic.term_pinyin = ["fang xiang", "de"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut direction = product_candidate("方向的", "fang xiang de", 15.28, 2);
    direction.terms = ["方向", "的"].into_iter().map(str::to_owned).collect();
    direction.term_pinyin = ["fang xiang", "de"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let exact = CandidateResolution {
        consumed_input_bytes: "fangxiangde".len(),
        candidates: vec![aromatic, direction],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates(&lexicon, "fangxiangde", &exact, 16)
        .expect("suffix-scale product tiers");
    assert_eq!(selected[0].candidate.term, "方向的");
}

#[test]
fn product_exact_tier_protects_a_high_confidence_direct_whole() {
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&[
            ime_lexicon::SourceEntry {
                term: "鱼虾蟹".to_owned(),
                pinyin: "yu xia xie".to_owned(),
                weight: 18_000.0,
            },
            ime_lexicon::SourceEntry {
                term: "鱼".to_owned(),
                pinyin: "yu".to_owned(),
                weight: 50_000.0,
            },
        ])
        .expect("encode protected whole lexicon"),
    )
    .expect("open protected whole lexicon");
    let mut distractor = product_candidate("余下些", "yu xia xie", 19.0, 2);
    distractor.terms = ["余下", "些"].into_iter().map(str::to_owned).collect();
    distractor.term_pinyin = ["yu xia", "xie"].into_iter().map(str::to_owned).collect();
    let exact = CandidateResolution {
        consumed_input_bytes: "yuxiaxie".len(),
        candidates: vec![
            product_candidate("鱼虾蟹", "yu xia xie", 18_000.0, 3),
            distractor,
        ],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates(&lexicon, "yuxiaxie", &exact, 16)
        .expect("protected whole product tiers");
    assert_eq!(selected[0].candidate.term, "鱼虾蟹");
    assert!(
        !selected
            .iter()
            .any(|choice| choice.candidate.term == "余下些")
    );
}

#[test]
fn product_exact_tier_restores_a_strong_same_surface_whole_in_decoder_position() {
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&[
            ime_lexicon::SourceEntry {
                term: "接下来".to_owned(),
                pinyin: "jie xia lai".to_owned(),
                weight: 248_350.0,
            },
            ime_lexicon::SourceEntry {
                term: "截下来".to_owned(),
                pinyin: "jie xia lai".to_owned(),
                weight: 1_180.0,
            },
            ime_lexicon::SourceEntry {
                term: "接".to_owned(),
                pinyin: "jie".to_owned(),
                weight: 50_000.0,
            },
        ])
        .expect("encode same-surface whole lexicon"),
    )
    .expect("open same-surface whole lexicon");
    let mut composed = product_candidate("接下来", "jie xia lai", 11.45, 2);
    composed.terms = ["接", "下来"].into_iter().map(str::to_owned).collect();
    composed.term_pinyin = ["jie", "xia lai"].into_iter().map(str::to_owned).collect();
    let exact = CandidateResolution {
        consumed_input_bytes: "jiexialai".len(),
        candidates: vec![
            composed,
            product_candidate("截下来", "jie xia lai", 1_180.0, 3),
        ],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates(&lexicon, "jiexialai", &exact, 16)
        .expect("same-surface whole product tiers");
    assert_eq!(selected[0].candidate.term, "接下来");
    assert_eq!(selected[0].candidate.terms, ["接下来"]);
}

#[test]
fn global_domain_profile_reranks_existing_wholes_without_bypassing_quality_tiers() {
    let fresh_user_data = UserData::default();
    let mut contextual = vec![
        product_choice("花香", "hua xiang", 67_850.0, "huaxiang".len()),
        product_choice("画像", "hua xiang", 43_605.0, "huaxiang".len()),
    ];
    rerank_personalized_candidates(
        &fresh_user_data,
        "huaxiang".len(),
        10,
        "全局领域",
        &[],
        "huaxiang",
        &mut contextual,
    );
    assert_eq!(contextual[0].candidate.term, "画像");

    let mut lexical_echo = vec![
        product_choice("悬疑", "xuan yi", 24_235.0, "xuanyi".len()),
        product_choice("选一", "xuan yi", 6_385.0, "xuanyi".len()),
    ];
    rerank_personalized_candidates(
        &fresh_user_data,
        "xuanyi".len(),
        10,
        "这个选项",
        &[],
        "xuanyi",
        &mut lexical_echo,
    );
    assert_eq!(lexical_echo[0].candidate.term, "选一");

    let mut user_data = UserData::default();
    for selected in ["编译代码", "线程调试", "数据库接口"] {
        assert_eq!(
            user_data.record_global_domain_selection(10, selected, false),
            LearningOutcome::Updated
        );
    }

    let mut candidates = vec![
        product_choice("借口", "jie kou", 100.0, "jiekou".len()),
        product_choice("接口", "jie kou", 90.0, "jiekou".len()),
    ];
    rerank_personalized_candidates(
        &user_data,
        "jiekou".len(),
        10,
        "",
        &[],
        "jiekou",
        &mut candidates,
    );
    assert_eq!(candidates[0].candidate.term, "接口");

    let mut gated = vec![
        product_choice("借口", "jie kou", 100.0, "jiekou".len()),
        product_choice("借", "jie", 1_000.0, "jie".len()),
        product_choice("接口", "jie kou", 90.0, "jiekou".len()),
    ];
    rerank_personalized_candidates(
        &user_data,
        "jiekou".len(),
        10,
        "",
        &[],
        "jiekou",
        &mut gated,
    );
    assert_eq!(
        gated
            .iter()
            .map(|choice| choice.candidate.term.as_str())
            .collect::<Vec<_>>(),
        ["借口", "借", "接口"],
        "global domain evidence must not lift a deferred whole across an escape hatch"
    );
}

#[test]
fn product_homepage_defers_weak_or_recall_only_wholes_but_keeps_them_selectable() {
    let word_entries = [
        ("胜利", 434_465.0, LexiconLayerRole::Trusted),
        ("生理", 244_545.0, LexiconLayerRole::Trusted),
        ("省里", 31_855.0, LexiconLayerRole::Trusted),
        ("省力", 31_010.0, LexiconLayerRole::Trusted),
        ("省立", 11_910.0, LexiconLayerRole::Trusted),
        ("升力", 6_867.0, LexiconLayerRole::Trusted),
        ("生力", 4_513.0, LexiconLayerRole::RecallOnly),
        ("生梨", 4_336.0, LexiconLayerRole::RecallOnly),
    ];
    let single_entries = [
        ("生", 4_966_773.0),
        ("声", 3_671_271.0),
        ("圣", 413_460.0),
        ("胜", 411_127.0),
        ("升", 307_512.0),
        ("省", 235_937.0),
        ("剩", 214_523.0),
        ("盛", 202_048.0),
        ("绳", 70_768.0),
    ];
    let mut entries = word_entries
        .into_iter()
        .map(|(term, weight, role)| ime_lexicon::LayeredSourceEntry {
            entry: ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: "sheng li".to_owned(),
                weight,
            },
            role,
        })
        .collect::<Vec<_>>();
    entries.extend(single_entries.into_iter().map(|(term, weight)| {
        ime_lexicon::LayeredSourceEntry {
            entry: ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: "sheng".to_owned(),
                weight,
            },
            role: LexiconLayerRole::Trusted,
        }
    }));
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode_layered(&entries).expect("encode layered homepage lexicon"),
    )
    .expect("open layered homepage lexicon");
    let exact = lexicon
        .query_or_decode_longest_prefix("shengli", 16, DEFAULT_BEAM_WIDTH)
        .expect("resolve homepage candidates")
        .expect("exact homepage candidates");

    let mut selected =
        product_decode_candidates(&lexicon, "shengli", &exact, 16).expect("homepage tiers");
    let terms = selected
        .iter()
        .map(|choice| choice.candidate.term.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        &terms[..6],
        &["胜利", "生理", "省里", "省力", "省立", "升力"]
    );
    assert!(
        terms[..CANDIDATE_PAGE_SIZE]
            .iter()
            .all(|term| !["生力", "生梨"].contains(term))
    );
    for deferred in ["生力", "生梨"] {
        assert!(
            terms[CANDIDATE_PAGE_SIZE..].contains(&deferred),
            "{deferred} should remain reachable on a later page"
        );
    }
    drop(terms);

    rerank_personalized_candidates(
        &UserData::default(),
        "shengli".len(),
        0,
        "",
        &[],
        "shengli",
        &mut selected,
    );
    assert!(
        selected[..CANDIDATE_PAGE_SIZE]
            .iter()
            .all(|choice| !["生力", "生梨"].contains(&choice.candidate.term.as_str()))
    );

    let mut personalized = UserData::default();
    assert_eq!(
        personalized.record_candidate_selection(
            ime_lexicon::stable_candidate_id("生力", "sheng li"),
            0,
            false,
        ),
        LearningOutcome::Updated
    );
    assert_eq!(
        personalized.record_candidate_selection(
            ime_lexicon::stable_candidate_id("生力", "sheng li"),
            1,
            false,
        ),
        LearningOutcome::Updated
    );
    rerank_personalized_candidates(
        &personalized,
        "shengli".len(),
        0,
        "",
        &[],
        "shengli",
        &mut selected,
    );
    assert_eq!(selected[0].candidate.term, "生力");

    let mut contextual = exact.clone();
    let promoted = contextual
        .candidates
        .iter()
        .position(|candidate| candidate.term == "生力")
        .expect("recall-only contextual candidate");
    contextual.candidates.swap(0, promoted);
    let contextual_selected = product_decode_candidates(&lexicon, "shengli", &contextual, 16)
        .expect("context-promoted homepage tiers");
    assert_eq!(contextual_selected[0].candidate.term, "生力");
}

#[test]
fn product_homepage_reserves_bounded_slots_for_qualified_exact_recall_words() {
    let word_entries = [
        ("收评", 5_889.0),
        ("收平", 5_848.0),
        ("首屏", 5_805.0),
        ("首评", 5_269.0),
        ("寿屏", 215.0),
    ];
    let single_entries = [
        ("收", 900_000.0),
        ("手", 800_000.0),
        ("首", 700_000.0),
        ("守", 600_000.0),
        ("受", 500_000.0),
        ("售", 400_000.0),
        ("瘦", 300_000.0),
        ("兽", 200_000.0),
        ("寿", 100_000.0),
    ];
    let mut entries = word_entries
        .into_iter()
        .map(|(term, weight)| ime_lexicon::LayeredSourceEntry {
            entry: ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: "shou ping".to_owned(),
                weight,
            },
            role: LexiconLayerRole::RecallOnly,
        })
        .collect::<Vec<_>>();
    entries.extend(single_entries.into_iter().map(|(term, weight)| {
        ime_lexicon::LayeredSourceEntry {
            entry: ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: "shou".to_owned(),
                weight,
            },
            role: LexiconLayerRole::Trusted,
        }
    }));
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode_layered(&entries).expect("encode qualified recall homepage lexicon"),
    )
    .expect("open qualified recall homepage lexicon");
    let exact = lexicon
        .query_or_decode_longest_prefix("shouping", 16, DEFAULT_BEAM_WIDTH)
        .expect("resolve qualified recall homepage")
        .expect("exact qualified recall candidates");

    let selected = product_decode_candidates(&lexicon, "shouping", &exact, 16)
        .expect("qualified recall homepage tiers");
    let terms = selected
        .iter()
        .map(|choice| choice.candidate.term.as_str())
        .collect::<Vec<_>>();
    assert_eq!(&terms[..4], &["收评", "收平", "首屏", "首评"]);
    assert!(terms[CANDIDATE_PAGE_SIZE..].contains(&"寿屏"));
}

#[test]
fn product_surface_dedup_keeps_the_stronger_word_boundary_representation() {
    let mut split = product_candidate("那就选一", "na jiu xuan yi", 15.4, 2);
    split.terms = ["那就", "选", "一"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    split.term_pinyin = ["na jiu", "xuan", "yi"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    split.lexical_coverage.total_syllables = 4;

    let mut whole = product_candidate("那就选一", "na jiu xuan yi", 13.8, 4);
    whole.terms = ["那就", "选一"].into_iter().map(str::to_owned).collect();
    whole.term_pinyin = ["na jiu", "xuan yi"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    whole.lexical_coverage.total_syllables = 4;

    let mut output = Vec::new();
    push_product_decode_candidate(&mut output, split, "najiuxuanyi".len(), 16);
    push_product_decode_candidate(&mut output, whole, "najiuxuanyi".len(), 16);
    assert_eq!(output.len(), 1);
    assert_eq!(output[0].candidate.terms, ["那就", "选一"]);
    assert_eq!(output[0].candidate.lexical_coverage.covered_syllables, 4);
    assert_eq!(output[0].candidate.weight, 15.4);

    let mut candidates = vec![
        product_candidate("那就选一", "na jiu xuan yi", 15.4, 2),
        output.remove(0).candidate,
    ];
    candidates[0].lexical_coverage.total_syllables = 4;
    candidates[0].terms = ["那就", "选", "一"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    candidates[0].term_pinyin = ["na jiu", "xuan", "yi"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    canonicalize_candidate_representations(&mut candidates);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].terms, ["那就", "选一"]);
    assert_eq!(candidates[0].weight, 15.4);

    let mut single_chain = product_candidate("这个也是", "zhe ge ye shi", 18.53, 0);
    single_chain.lexical_coverage.total_syllables = 4;
    single_chain.terms = ["这", "个", "也", "是"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    single_chain.term_pinyin = ["zhe", "ge", "ye", "shi"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut lexical_chain = product_candidate("这个也是", "zhe ge ye shi", 18.26, 4);
    lexical_chain.lexical_coverage.total_syllables = 4;
    lexical_chain.terms = ["这个", "也是"].into_iter().map(str::to_owned).collect();
    lexical_chain.term_pinyin = ["zhe ge", "ye shi"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut all_single_then_lexical = vec![single_chain, lexical_chain];
    canonicalize_candidate_representations(&mut all_single_then_lexical);
    assert_eq!(all_single_then_lexical.len(), 1);
    assert_eq!(all_single_then_lexical[0].terms, ["这个", "也是"]);
    assert_eq!(all_single_then_lexical[0].weight, 18.53);

    let mut phrase_anchor = product_candidate("下一个词", "xia yi ge ci", 18.0, 3);
    phrase_anchor.lexical_coverage.total_syllables = 4;
    phrase_anchor.terms = ["下", "一个词"].into_iter().map(str::to_owned).collect();
    phrase_anchor.term_pinyin = ["xia", "yi ge ci"].into_iter().map(str::to_owned).collect();
    let mut unrelated_resegmentation = product_candidate("下一个词", "xia yi ge ci", 15.0, 4);
    unrelated_resegmentation.lexical_coverage.total_syllables = 4;
    unrelated_resegmentation.terms = ["下一", "个词"].into_iter().map(str::to_owned).collect();
    unrelated_resegmentation.term_pinyin =
        ["xia yi", "ge ci"].into_iter().map(str::to_owned).collect();
    let mut different_anchor = vec![phrase_anchor, unrelated_resegmentation];
    canonicalize_candidate_representations(&mut different_anchor);
    assert_eq!(different_anchor.len(), 1);
    assert_eq!(different_anchor[0].terms, ["下", "一个词"]);

    let mut consumed_head = product_candidate("太久远", "tai jiu yuan", 8.96, 2);
    consumed_head.lexical_coverage.total_syllables = 3;
    consumed_head.terms = ["太久", "远"].into_iter().map(str::to_owned).collect();
    consumed_head.term_pinyin = ["tai jiu", "yuan"].into_iter().map(str::to_owned).collect();
    let mut associated_tail = product_candidate("太久远", "tai jiu yuan", 8.65, 2);
    associated_tail.lexical_coverage.total_syllables = 3;
    associated_tail.terms = ["太", "久远"].into_iter().map(str::to_owned).collect();
    associated_tail.term_pinyin = ["tai", "jiu yuan"].into_iter().map(str::to_owned).collect();
    let mut relation_backed = vec![consumed_head, associated_tail];
    canonicalize_candidate_representations_by(&mut relation_backed, |candidate| {
        Some(if candidate.terms[0] == "太" {
            0.30
        } else {
            -0.20
        })
    });
    assert_eq!(relation_backed.len(), 1);
    assert_eq!(relation_backed[0].terms, ["太", "久远"]);
    assert_eq!(relation_backed[0].weight, 8.96);
}

#[test]
fn singleton_head_merge_keeps_existing_word_spans_and_best_surface_score() {
    for (singletons, merged, readings) in [
        (
            ["来", "吃", "月饼"],
            ["来吃", "月饼"],
            ["lai", "chi", "yue bing"],
        ),
        (
            ["想", "喝", "咖啡"],
            ["想喝", "咖啡"],
            ["xiang", "he", "ka fei"],
        ),
        (
            ["去", "看", "电影"],
            ["去看", "电影"],
            ["qu", "kan", "dian ying"],
        ),
    ] {
        let mut split = product_candidate(&singletons.concat(), &readings.join(" "), 14.3, 2);
        split.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
        split.terms = singletons.map(str::to_owned).to_vec();
        split.term_pinyin = readings.map(str::to_owned).to_vec();
        let mut lexical = split.clone();
        lexical.terms = merged.map(str::to_owned).to_vec();
        lexical.term_pinyin = vec![
            format!("{} {}", readings[0], readings[1]),
            readings[2].into(),
        ];
        lexical.lexical_coverage.covered_syllables = 4;
        lexical.weight = 13.9;
        let mut candidates = vec![split, lexical];
        let mut model_candidates = candidates.clone();
        canonicalize_candidate_representations(&mut model_candidates);
        assert_eq!(model_candidates[0].terms, singletons);
        canonicalize_primary_candidate_representations(&mut candidates);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].terms, merged);
        assert_eq!(candidates[0].lexical_coverage.covered_syllables, 4);
        assert_eq!(candidates[0].weight, 14.3);
    }
}

#[test]
fn singleton_head_repair_does_not_qualify_a_lower_alternate_syllable_path() {
    let mut winner = product_candidate("我导出一张", "wo dao chu yi zhang", 22.0, 4);
    winner.terms = ["我", "导出", "一张"].map(str::to_owned).to_vec();
    winner.term_pinyin = ["wo", "dao chu", "yi zhang"].map(str::to_owned).to_vec();
    let mut split = product_candidate("我大哦出一张", "wo da o chu yi zhang", 18.0, 2);
    split.terms = ["我", "大", "哦", "出", "一张"].map(str::to_owned).to_vec();
    split.term_pinyin = ["wo", "da", "o", "chu", "yi zhang"]
        .map(str::to_owned)
        .to_vec();
    let mut merged = split.clone();
    merged.terms = ["我大", "哦出", "一张"].map(str::to_owned).to_vec();
    merged.term_pinyin = ["wo da", "o chu", "yi zhang"].map(str::to_owned).to_vec();
    merged.lexical_coverage.covered_syllables = 6;
    let mut candidates = vec![winner, split.clone(), merged];
    canonicalize_primary_candidate_representations(&mut candidates);
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[1].terms, split.terms);
    assert_eq!(candidates[1].lexical_coverage.covered_syllables, 2);
}

#[test]
fn singleton_head_repair_cannot_borrow_split_score_to_beat_a_stronger_lexical_path() {
    let path = |terms: &[&str], readings: &[&str], score, coverage| {
        let mut value = product_candidate(&terms.concat(), &readings.join(" "), score, coverage);
        value.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
        value.terms = terms.iter().map(|term| (*term).into()).collect();
        value.term_pinyin = readings.iter().map(|reading| (*reading).into()).collect();
        value
    };
    let raw = "duiyoujuedingmingtianqukanpengyou";
    let resolution = CandidateResolution {
        kind: CandidateResolutionKind::Decoded,
        consumed_input_bytes: raw.len(),
        candidates: vec![
            path(
                &["对", "有", "决定", "明天", "去看", "朋友"],
                &["dui", "you", "jue ding", "ming tian", "qu kan", "peng you"],
                44.210014,
                8,
            ),
            path(
                &["队友", "决定", "明天", "去看", "朋友"],
                &["dui you", "jue ding", "ming tian", "qu kan", "peng you"],
                43.262299,
                10,
            ),
            path(
                &["对有", "决定", "明天", "去看", "朋友"],
                &["dui you", "jue ding", "ming tian", "qu kan", "peng you"],
                43.141712,
                10,
            ),
        ],
        correction: None,
        correction_count: 0,
        correction_cost: 0,
    };
    let mut candidates = resolution.candidates;
    canonicalize_primary_candidate_representations(&mut candidates);
    assert_eq!(
        candidates[0].terms,
        ["对", "有", "决定", "明天", "去看", "朋友"]
    );
    assert_eq!(candidates[0].lexical_coverage.covered_syllables, 8);
    assert_eq!(
        candidates[1].terms,
        ["队友", "决定", "明天", "去看", "朋友"]
    );
}

#[test]
fn singleton_head_merge_reaches_actual_primary_before_a_lower_scoring_homophone() {
    let entries = [
        ("来", "lai"),
        ("吃", "chi"),
        ("来吃", "lai chi"),
        ("来迟", "lai chi"),
        ("月饼", "yue bing"),
    ]
    .into_iter()
    .map(|(term, pinyin)| ime_lexicon::SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight: 100.0,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
    let path = |terms: &[&str], readings: &[&str], score, coverage| {
        let mut candidate =
            product_candidate(&terms.concat(), &readings.join(" "), score, coverage);
        candidate.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
        candidate.terms = terms.iter().map(|value| (*value).into()).collect();
        candidate.term_pinyin = readings.iter().map(|value| (*value).into()).collect();
        candidate
    };
    let raw = "laichiyuebing";
    let resolution = CandidateResolution {
        kind: CandidateResolutionKind::Decoded,
        consumed_input_bytes: raw.len(),
        candidates: vec![
            path(
                &["来", "吃", "月饼"],
                &["lai", "chi", "yue bing"],
                14.308464,
                2,
            ),
            path(&["来吃", "月饼"], &["lai chi", "yue bing"], 13.924267, 4),
            path(&["来迟", "月饼"], &["lai chi", "yue bing"], 12.570488, 4),
        ],
        correction: None,
        correction_count: 0,
        correction_cost: 0,
    };
    let primary = baseline_product_candidates(&lexicon, raw, &resolution, 64, false).unwrap();
    assert_eq!(primary[0].candidate.term, "来吃月饼");
    assert_eq!(primary[0].consumed_input_bytes, raw.len());
    assert_eq!(primary[0].candidate.weight, 14.308464);
    assert!(primary.iter().any(|choice| {
        choice.candidate.term == "来迟月饼" && choice.consumed_input_bytes == raw.len()
    }));
    assert_eq!(
        primary
            .iter()
            .filter(|row| row.candidate.term == "来吃月饼")
            .count(),
        1
    );
}

#[test]
fn attributive_recall_keeps_attested_boundaries_and_their_own_scores() {
    let entries = [
        ("自学", "zi xue"),
        ("西德边界", "xi de bian jie"),
        ("自学习", "zi xue xi"),
        ("学习", "xue xi"),
        ("自", "zi"),
        ("的", "de"),
        ("便捷", "bian jie"),
        ("边界", "bian jie"),
    ]
    .into_iter()
    .map(|(term, pinyin)| ime_lexicon::SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight: 100.0,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
    let path = |terms: &[&str], readings: &[&str], score, coverage| {
        let mut candidate =
            product_candidate(&terms.concat(), &readings.join(" "), score, coverage);
        candidate.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
        candidate.terms = terms.iter().map(|value| (*value).into()).collect();
        candidate.term_pinyin = readings.iter().map(|value| (*value).into()).collect();
        candidate
    };
    let raw = "zixuexidebianjie";
    let resolution = CandidateResolution {
        kind: CandidateResolutionKind::Decoded,
        consumed_input_bytes: raw.len(),
        candidates: vec![
            path(
                &["自学", "西德边界"],
                &["zi xue", "xi de bian jie"],
                28.28912,
                6,
            ),
            path(
                &["自", "学习", "的", "便捷"],
                &["zi", "xue xi", "de", "bian jie"],
                27.310514,
                4,
            ),
            path(
                &["自", "学习", "的", "边界"],
                &["zi", "xue xi", "de", "bian jie"],
                27.036184,
                4,
            ),
            path(
                &["自学习", "的", "便捷"],
                &["zi xue xi", "de", "bian jie"],
                26.254463,
                5,
            ),
            path(
                &["自学习", "的", "边界"],
                &["zi xue xi", "de", "bian jie"],
                25.980133,
                5,
            ),
        ],
        correction: None,
        correction_count: 0,
        correction_cost: 0,
    };
    let primary = baseline_product_candidates(&lexicon, raw, &resolution, 64, false).unwrap();
    assert_eq!(
        primary
            .iter()
            .take(2)
            .map(|c| c.candidate.term.as_str())
            .collect::<Vec<_>>(),
        ["自学西德边界", "自学习的边界"]
    );
    assert!(!primary.iter().any(|c| c.candidate.term == "自学习的便捷"));
    for (choice, original) in primary[..2]
        .iter()
        .zip([&resolution.candidates[0], &resolution.candidates[4]])
    {
        assert_eq!(choice.candidate.stable_id, original.stable_id);
        assert_eq!(choice.candidate.weight, original.weight);
        assert_eq!(choice.candidate.terms, original.terms);
        assert_eq!(choice.consumed_input_bytes, raw.len());
    }
    assert_eq!(resolution.candidates[1].terms, ["自", "学习", "的", "便捷"]);
    assert!(
        primary
            .iter()
            .any(|c| c.candidate.term == "自学" && c.consumed_input_bytes == 5)
    );

    // Neither a high-scoring fragmented spelling nor untrusted/malformed metadata
    // may lend authority to an otherwise ineligible lexical representation.
    for variant in 0..6 {
        let mut rejected = resolution.clone();
        for candidate in &mut rejected.candidates[3..] {
            match variant {
                0 => candidate.weight = 20.0,
                1 => candidate.source_role = LexiconLayerRole::RecallOnly,
                2 => candidate.term_pinyin[1] = "di".into(),
                3 => candidate.terms[0] = "紫学习".into(),
                4 => candidate.weight = f32::NAN,
                _ => candidate.lexical_coverage.covered_syllables = 6,
            }
        }
        let choices = baseline_product_candidates(&lexicon, raw, &rejected, 64, false).unwrap();
        assert!(
            !choices.iter().any(|c| c.candidate.term == "自学习的边界"),
            "variant {variant}"
        );
    }
    let missing_entries = entries
        .into_iter()
        .filter(|entry| entry.term != "自学习")
        .collect::<Vec<_>>();
    let missing = Lexicon::from_bytes(ime_lexicon::encode(&missing_entries).unwrap()).unwrap();
    let choices = baseline_product_candidates(&missing, raw, &resolution, 64, false).unwrap();
    assert!(!choices.iter().any(|c| c.candidate.term == "自学习的边界"));
    for limit in [1, 2, 3] {
        let choices =
            baseline_product_candidates(&lexicon, raw, &resolution, limit, false).unwrap();
        assert!(choices.len() <= limit);
        assert_eq!(choices[0].candidate.term, "自学西德边界");
    }
}

#[test]
fn reported_judgment_baseline_keeps_the_best_surface_score_above_a_remote_particle_path() {
    let entries = [
        ("来", "lai"),
        ("判断", "pan duan"),
        ("下", "xia"),
        ("啊", "a"),
    ]
    .into_iter()
    .map(|(term, pinyin)| ime_lexicon::SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight: 100.0,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
    let path = |terms: &[&str], readings: &[&str], score: f32, covered| {
        let mut value = product_candidate(&terms.concat(), &readings.join(" "), score, covered);
        value.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
        value.terms = terms.iter().map(|term| (*term).into()).collect();
        value.term_pinyin = readings.iter().map(|reading| (*reading).into()).collect();
        value
    };
    let resolution = CandidateResolution {
        kind: CandidateResolutionKind::Decoded,
        consumed_input_bytes: 13,
        candidates: vec![
            path(
                &["来", "判断", "下"],
                &["lai", "pan duan", "xia"],
                17.597359,
                2,
            ),
            path(&["来判断", "下"], &["lai pan duan", "xia"], 11.458053, 3),
            path(
                &["来", "盘", "段曦", "啊"],
                &["lai", "pan", "duan xi", "a"],
                8.43812,
                2,
            ),
        ],
        correction: None,
        correction_count: 0,
        correction_cost: 0,
    };
    let selected =
        baseline_product_candidates(&lexicon, "laipanduanxia", &resolution, 64, false).unwrap();
    assert_eq!(selected[0].candidate.term, "来判断下");
    assert!((selected[0].candidate.base_log_score() - 17.597359).abs() < 0.00001);
    assert_eq!(selected[0].consumed_input_bytes, 13);
    let unique = selected
        .iter()
        .filter(|choice| choice.candidate.term == "来判断下")
        .count();
    assert_eq!(unique, 1);
}

#[test]
fn exact_single_syllable_cannot_import_the_previous_compositions_cached_paths() {
    let entries = [
        ("相比", "xiang bi"),
        ("想必", "xiang bi"),
        ("相", "xiang"),
        ("比", "bi"),
        ("皇", "huang"),
        ("黄", "huang"),
        ("荒", "huang"),
        ("慌", "huang"),
        ("煌", "huang"),
        ("谎", "huang"),
        ("恍", "huang"),
        ("惶", "huang"),
        ("蝗", "huang"),
        ("簧", "huang"),
    ]
    .into_iter()
    .map(|(term, pinyin)| ime_lexicon::SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight: 100.0,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();
    decoder
        .resolve_with_policy(
            &lexicon,
            "xiangbi",
            64,
            DEFAULT_BEAM_WIDTH,
            TolerancePolicy::disabled(),
        )
        .unwrap();
    let current = decoder
        .resolve_with_policy(
            &lexicon,
            "huang",
            64,
            DEFAULT_BEAM_WIDTH,
            TolerancePolicy::disabled(),
        )
        .unwrap()
        .unwrap();
    assert!(
        decoder
            .cached_recall_candidates(64)
            .iter()
            .any(|candidate| candidate.pinyin == "xiang bi")
    );
    let scoped = cached_recall_for_resolution(&decoder, "huang", &current, 64);
    assert!(scoped.iter().all(|candidate| candidate.pinyin == "huang"));
    assert!(!scoped.iter().any(|candidate| candidate.term == "相比"));
}

#[test]
fn interior_recall_preserves_word_anchors_and_rejects_embedded_particles() {
    let entries = [
        ("候选字", "hou xuan zi"),
        ("选自", "xuan zi"),
        ("三列", "san lie"),
        ("推延", "tui yan"),
        ("选吧", "xuan ba"),
    ]
    .into_iter()
    .map(|(term, pinyin)| ime_lexicon::SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight: 100.0,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
    let path = |terms: &[&str], readings: &[&str], covered: usize| {
        let mut candidate = product_candidate(&terms.concat(), &readings.join(" "), 10.0, covered);
        candidate.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
        candidate.terms = terms.iter().map(|value| (*value).into()).collect();
        candidate.term_pinyin = readings.iter().map(|value| (*value).into()).collect();
        candidate
    };
    let check = |raw: &str, base: Candidate, alternatives: Vec<Candidate>| {
        let mut output = vec![ProductDecodeCandidate {
            candidate: base.clone(),
            consumed_input_bytes: raw.len(),
        }];
        let resolution = CandidateResolution {
            candidates: std::iter::once(base).chain(alternatives).collect(),
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: raw.len(),
            correction: None,
            correction_count: 0,
            correction_cost: 0,
        };
        append_supported_interior_homophones(&lexicon, raw, &resolution, 64, &mut output).unwrap();
        output
            .into_iter()
            .map(|choice| choice.candidate.term)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        check(
            "houxuanziyediushi",
            path(
                &["候选", "子", "也丢失"],
                &["hou xuan", "zi", "ye diu shi"],
                5
            ),
            vec![
                path(
                    &["候选", "自", "也丢失"],
                    &["hou xuan", "zi", "ye diu shi"],
                    5
                ),
                path(&["候选字", "也丢失"], &["hou xuan zi", "ye diu shi"], 6)
            ]
        ),
        ["候选子也丢失", "候选字也丢失"]
    );
    assert_eq!(
        check(
            "zhesanliehebingdaoyiqi",
            path(
                &["这", "散列", "合并", "到一起"],
                &["zhe", "san lie", "he bing", "dao yi qi"],
                7
            ),
            vec![path(
                &["这", "三", "列", "合并", "到一起"],
                &["zhe", "san", "lie", "he bing", "dao yi qi"],
                5
            )]
        ),
        ["这散列合并到一起", "这三列合并到一起"]
    );
    assert_eq!(
        check(
            "tuiyanguocheng",
            path(&["推演", "过程"], &["tui yan", "guo cheng"], 4),
            vec![path(&["推延", "过程"], &["tui yan", "guo cheng"], 4)]
        ),
        ["推演过程"]
    );
    assert_eq!(
        check(
            "quanxuanbachulai",
            path(&["全", "选拔", "出来"], &["quan", "xuan ba", "chu lai"], 4),
            vec![path(
                &["全", "选", "吧", "出来"],
                &["quan", "xuan", "ba", "chu lai"],
                2
            )]
        ),
        ["全选拔出来"]
    );
}

#[test]
fn composition_relation_can_promote_a_trusted_same_head_tail() {
    let mut base = product_candidate("太救援", "tai jiu yuan", 11.15, 2);
    base.lexical_coverage.total_syllables = 3;
    base.terms = ["太", "救援"].into_iter().map(str::to_owned).collect();
    base.term_pinyin = ["tai", "jiu yuan"].into_iter().map(str::to_owned).collect();
    let mut associated = product_candidate("太久远", "tai jiu yuan", 8.96, 2);
    associated.lexical_coverage.total_syllables = 3;
    associated.terms = ["太", "久远"].into_iter().map(str::to_owned).collect();
    associated.term_pinyin = ["tai", "jiu yuan"].into_iter().map(str::to_owned).collect();

    let base_components = CompositionScoreComponents {
        word: -0.02,
        character: Some(0.0),
    };
    let associated_components = CompositionScoreComponents {
        word: 0.26,
        character: Some(0.0),
    };
    assert!(
        association_supported_same_head_alternate(
            &associated,
            &base,
            associated_components,
            base_components,
            true,
        )
        .is_some()
    );

    assert!(
        association_supported_same_head_alternate(
            &associated,
            &base,
            associated_components,
            base_components,
            false,
        )
        .is_none()
    );

    associated.terms[0] = "台".to_owned();
    assert!(
        association_supported_same_head_alternate(
            &associated,
            &base,
            associated_components,
            base_components,
            true,
        )
        .is_none()
    );
}

#[test]
fn positive_word_association_qualifies_only_a_bounded_same_boundary_homepage_head() {
    let mut base = product_candidate("提不平", "ti bu ping", 8.980_269, 2);
    base.terms = ["提", "不平"].into_iter().map(str::to_owned).collect();
    base.term_pinyin = ["ti", "bu ping"].into_iter().map(str::to_owned).collect();
    let mut kick = product_candidate("踢不平", "ti bu ping", 6.799_478, 2);
    kick.terms = ["踢", "不平"].into_iter().map(str::to_owned).collect();
    kick.term_pinyin = ["ti", "bu ping"].into_iter().map(str::to_owned).collect();
    let supported = CompositionScoreComponents {
        word: COMPOSITION_FTRL_MIN_FUSED_DELTA + 0.001,
        character: None,
    };
    assert!(
        association_supported_homepage_head_candidate(&kick, &base, supported, "tibuping")
            .is_some()
    );

    let unsupported = CompositionScoreComponents {
        word: COMPOSITION_FTRL_MIN_FUSED_DELTA - 0.001,
        character: None,
    };
    assert!(
        association_supported_homepage_head_candidate(&kick, &base, unsupported, "tibuping")
            .is_none()
    );

    let mut cross_boundary = product_candidate("替补平", "ti bu ping", 8.944_494, 2);
    cross_boundary.terms = ["替补", "平"].into_iter().map(str::to_owned).collect();
    cross_boundary.term_pinyin = ["ti bu", "ping"].into_iter().map(str::to_owned).collect();
    assert!(
        association_supported_homepage_head_candidate(
            &cross_boundary,
            &base,
            supported,
            "tibuping"
        )
        .is_none()
    );

    let mut transform = product_candidate("请改造", "qing gai zao", 13.086, 2);
    transform.terms = ["请", "改造"].into_iter().map(str::to_owned).collect();
    transform.term_pinyin = ["qing", "gai zao"].into_iter().map(str::to_owned).collect();
    let mut word_salad = product_candidate("清改造", "qing gai zao", 11.389, 2);
    word_salad.terms = ["清", "改造"].into_iter().map(str::to_owned).collect();
    word_salad.term_pinyin = ["qing", "gai zao"].into_iter().map(str::to_owned).collect();
    assert!(
        association_supported_homepage_head_candidate(
            &word_salad,
            &transform,
            CompositionScoreComponents {
                word: -0.001,
                character: None,
            },
            "qinggaizao"
        )
        .is_none()
    );
}

#[test]
fn decoded_homepage_keeps_three_complete_compositions_then_partial_selection() {
    let complete = |text: &str, stable_id: u64| ProductDecodeCandidate {
        candidate: Candidate {
            stable_id,
            term: text.to_owned(),
            pinyin: "ti bu ping".to_owned(),
            weight: 1.0,
            score_kind: ime_lexicon::CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 3,
            },
            terms: [text].into_iter().map(str::to_owned).collect(),
            term_pinyin: ["ti bu ping"].into_iter().map(str::to_owned).collect(),
        },
        consumed_input_bytes: "tibuping".len(),
    };
    let partial = |text: &str, stable_id: u64| ProductDecodeCandidate {
        candidate: Candidate {
            stable_id,
            term: text.to_owned(),
            pinyin: "ti".to_owned(),
            weight: 1.0,
            score_kind: ime_lexicon::CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 0,
                total_syllables: 1,
            },
            terms: [text].into_iter().map(str::to_owned).collect(),
            term_pinyin: ["ti"].into_iter().map(str::to_owned).collect(),
        },
        consumed_input_bytes: 2,
    };
    let mut candidates = vec![
        complete("提不平", 1),
        partial("提", 11),
        complete("题不平", 2),
        partial("题", 12),
        complete("体不平", 3),
        complete("替不平", 4),
        complete("踢不平", 5),
    ];

    organize_decoded_product_homepage(&mut candidates, "tibuping".len(), &[5]);

    assert_eq!(
        candidates
            .iter()
            .map(|candidate| candidate.candidate.term.as_str())
            .collect::<Vec<_>>(),
        ["提不平", "踢不平", "题不平", "提", "题"]
    );
    assert!(
        candidates[MAX_PRODUCT_HOMEPAGE_COMPOSITION_CANDIDATES..]
            .iter()
            .all(|candidate| candidate.consumed_input_bytes < "tibuping".len())
    );
}

#[test]
fn product_homepage_keeps_top_three_trusted_exact_wholes_before_single_characters() {
    let word_entries = [
        ("确实", 500_370.0),
        ("却是", 10_365.0),
        ("缺失", 9_257.0),
        ("确是", 7_000.0),
    ];
    let single_entries = [("确", 900_000.0), ("却", 800_000.0), ("缺", 700_000.0)];
    let entries = word_entries
        .into_iter()
        .map(|(term, weight)| ime_lexicon::SourceEntry {
            term: term.to_owned(),
            pinyin: "que shi".to_owned(),
            weight,
        })
        .chain(
            single_entries
                .into_iter()
                .map(|(term, weight)| ime_lexicon::SourceEntry {
                    term: term.to_owned(),
                    pinyin: "que".to_owned(),
                    weight,
                }),
        )
        .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&entries).expect("encode exact whole regression lexicon"),
    )
    .expect("open exact whole regression lexicon");
    let exact = lexicon
        .query_or_decode_longest_prefix("queshi", 16, DEFAULT_BEAM_WIDTH)
        .expect("resolve exact whole regression")
        .expect("exact whole candidates");

    let selected = product_decode_candidates(&lexicon, "queshi", &exact, 16)
        .expect("exact whole product tiers");
    assert_eq!(
        selected[..3]
            .iter()
            .map(|choice| choice.candidate.term.as_str())
            .collect::<Vec<_>>(),
        ["确实", "却是", "缺失"]
    );
    assert!(
        selected[..3]
            .iter()
            .all(|choice| { choice.consumed_input_bytes == "queshi".len() })
    );
}

#[test]
fn product_exact_tier_keeps_single_syllable_homophones_for_paging() {
    let terms = [
        "神", "深", "身", "甚", "什", "伸", "沈", "审", "申", "慎", "呻", "渗", "婶", "绅", "肾",
        "参",
    ];
    let entries = terms
        .iter()
        .enumerate()
        .map(|(index, term)| ime_lexicon::SourceEntry {
            term: (*term).to_owned(),
            pinyin: "shen".to_owned(),
            weight: 100.0 - index as f32,
        })
        .collect::<Vec<_>>();
    let lexicon =
        Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode single-syllable lexicon"))
            .expect("open single-syllable lexicon");
    let exact = CandidateResolution {
        consumed_input_bytes: 4,
        candidates: terms
            .into_iter()
            .enumerate()
            .map(|(index, term)| product_candidate(term, "shen", 100.0 - index as f32, 1))
            .collect(),
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected =
        product_decode_candidates(&lexicon, "shen", &exact, 16).expect("single-syllable tier");
    assert_eq!(selected.len(), terms.len());
    assert_eq!(selected[0].candidate.term, "神");
    assert_eq!(selected[8].candidate.term, "申");
}

#[test]
fn product_exact_tier_keeps_late_single_syllable_homophones_for_paging() {
    let terms = [
        "为", "位", "微", "未", "围", "卫", "威", "味", "唯", "维", "魏", "委", "伟", "违", "胃",
        "尾", "谓", "韦", "危", "薇", "畏", "尉", "慰", "纬", "伪",
    ];
    let entries = terms
        .iter()
        .enumerate()
        .map(|(index, term)| ime_lexicon::SourceEntry {
            term: (*term).to_owned(),
            pinyin: "wei".to_owned(),
            weight: 1_000.0 - index as f32,
        })
        .collect::<Vec<_>>();
    let lexicon =
        Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode wei homophones"))
            .expect("open wei homophones");
    let exact = CandidateResolution {
        consumed_input_bytes: "wei".len(),
        candidates: terms
            .iter()
            .take(16)
            .enumerate()
            .map(|(index, term)| product_candidate(term, "wei", 1_000.0 - index as f32, 1))
            .collect(),
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates(&lexicon, "wei", &exact, 32)
        .expect("late single-syllable homophones");
    let late_index = selected
        .iter()
        .position(|choice| choice.candidate.term == "伪")
        .expect("late homophone remains reachable");
    assert!(late_index >= CANDIDATE_PAGE_SIZE);
}

#[test]
fn reported_buyizhangka_keeps_late_leading_homophones_after_the_homepage() {
    let singles = ["不", "部", "步", "布", "补", "捕", "卜", "簿", "哺", "埠"];
    let mut entries = singles
        .iter()
        .enumerate()
        .map(|(index, text)| ime_lexicon::SourceEntry {
            term: (*text).to_owned(),
            pinyin: "bu".to_owned(),
            weight: 100_000.0 - index as f32 * 1_000.0,
        })
        .collect::<Vec<_>>();
    entries.push(ime_lexicon::SourceEntry {
        term: "一张卡".to_owned(),
        pinyin: "yi zhang ka".to_owned(),
        weight: 50_000.0,
    });
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
    let raw = "buyizhangka";
    let resolution = lexicon
        .query_or_decode_longest_prefix(raw, 32, DEFAULT_BEAM_WIDTH)
        .unwrap()
        .unwrap();
    let compact = product_decode_candidates(&lexicon, raw, &resolution, 64).unwrap();
    let selected = baseline_product_candidates(&lexicon, raw, &resolution, 64, false).unwrap();
    assert_eq!(
        selected[..5]
            .iter()
            .map(|c| c.candidate.term.as_str())
            .collect::<Vec<_>>(),
        compact[..5]
            .iter()
            .map(|c| c.candidate.term.as_str())
            .collect::<Vec<_>>()
    );
    for text in singles {
        let index = selected
            .iter()
            .position(|c| c.candidate.term == text)
            .unwrap_or_else(|| panic!("missing leading homophone {text}"));
        assert_eq!(selected[index].consumed_input_bytes, 2);
        if text == "补" {
            assert!(index >= CANDIDATE_PAGE_SIZE);
        }
    }
    for limit in [5, 8] {
        let bounded =
            baseline_product_candidates(&lexicon, raw, &resolution, limit, false).unwrap();
        assert_eq!(bounded.len(), limit);
        assert_eq!(
            bounded
                .iter()
                .map(|c| c.candidate.term.as_str())
                .collect::<Vec<_>>(),
            selected[..limit]
                .iter()
                .map(|c| c.candidate.term.as_str())
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn product_homepage_keeps_late_exact_wholes_reachable_after_escape_hatches() {
    let word_terms = [
        ("为时", 100_000.0),
        ("卫视", 90_000.0),
        ("威士", 80_000.0),
        ("微视", 2_000.0),
        ("未始", 1_900.0),
        ("为实", 1_800.0),
        ("维时", 1_700.0),
        ("违时", 1_600.0),
        ("委实", 1_500.0),
        ("喂食", 1_400.0),
        ("卫士", 1_300.0),
        ("未时", 1_200.0),
        ("纬世", 1_100.0),
        ("维世", 1_000.0),
        ("伪饰", 900.0),
        ("位势", 800.0),
        ("畏事", 700.0),
        ("伪史", 600.0),
    ];
    let single_terms = [
        ("为", 900_000.0),
        ("位", 800_000.0),
        ("微", 700_000.0),
        ("未", 600_000.0),
        ("卫", 500_000.0),
        ("威", 400_000.0),
        ("味", 300_000.0),
        ("围", 200_000.0),
        ("唯", 100_000.0),
    ];
    let entries = word_terms
        .into_iter()
        .map(|(term, weight)| ime_lexicon::SourceEntry {
            term: term.to_owned(),
            pinyin: "wei shi".to_owned(),
            weight,
        })
        .chain(
            single_terms
                .into_iter()
                .map(|(term, weight)| ime_lexicon::SourceEntry {
                    term: term.to_owned(),
                    pinyin: "wei".to_owned(),
                    weight,
                }),
        )
        .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&entries).expect("encode late exact whole lexicon"),
    )
    .expect("open late exact whole lexicon");
    let exact = lexicon
        .query_or_decode_longest_prefix("weishi", 8, DEFAULT_BEAM_WIDTH)
        .expect("resolve late exact wholes")
        .expect("exact late wholes");

    let selected = product_decode_candidates(&lexicon, "weishi", &exact, 32)
        .expect("late exact whole product tiers");
    let terms = selected
        .iter()
        .map(|choice| choice.candidate.term.as_str())
        .collect::<Vec<_>>();
    assert!(!terms[..CANDIDATE_PAGE_SIZE].contains(&"伪史"));
    assert!(
        terms[CANDIDATE_PAGE_SIZE..].contains(&"伪史"),
        "late exact whole should remain reachable on a later page"
    );
}

#[test]
fn product_exact_tier_keeps_all_exact_readings_ahead_of_typo_alternatives() {
    let entries = [
        ("还", "hai", 600.0),
        ("海", "hai", 500.0),
        ("孩", "hai", 400.0),
        ("害", "hai", 300.0),
        ("骇", "hai", 200.0),
        ("嗨", "hai", 100.0),
        ("好", "hao", 10_000.0),
        ("晒", "shai", 9_000.0),
        ("白", "bai", 8_000.0),
        ("该", "gai", 7_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon =
        Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode exact-tier lexicon"))
            .expect("open exact-tier lexicon");
    let exact = CandidateResolution {
        consumed_input_bytes: 3,
        candidates: [
            ("还", "hai", 600.0),
            ("好", "hao", 10_000.0),
            ("海", "hai", 500.0),
            ("晒", "shai", 9_000.0),
            ("孩", "hai", 400.0),
            ("害", "hai", 300.0),
            ("白", "bai", 8_000.0),
            ("该", "gai", 7_000.0),
        ]
        .into_iter()
        .map(|(term, pinyin, weight)| product_candidate(term, pinyin, weight, 1))
        .collect(),
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected =
        product_decode_candidates(&lexicon, "hai", &exact, 16).expect("exact-reading tiers");
    assert_eq!(
        selected[..6]
            .iter()
            .map(|choice| choice.candidate.term.as_str())
            .collect::<Vec<_>>(),
        ["还", "海", "孩", "害", "骇", "嗨"]
    );
    assert!(
        selected[..6]
            .iter()
            .all(|choice| choice.candidate.pinyin == "hai")
    );
    assert_eq!(selected[6].candidate.term, "好");
}

#[test]
fn product_decode_tiers_choose_coherent_boundaries_before_word_salad() {
    let lexicon = product_selection_lexicon();
    let decoded = CandidateResolution {
        consumed_input_bytes: "nizhexie".len(),
        candidates: vec![
            product_candidate("你这洗饿", "ni zhe xi e", 12.1, 2),
            product_candidate("你这些", "ni zhe xie", 11.3, 2),
        ],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let selected =
        product_decode_candidates(&lexicon, "nizhexie", &decoded, 16).expect("decoded tiers");
    assert_eq!(
        selected
            .iter()
            .map(|choice| choice.candidate.term.as_str())
            .collect::<Vec<_>>(),
        ["你这些", "你这", "你", "尼"]
    );

    let ambiguous = CandidateResolution {
        consumed_input_bytes: "zhehouxuan".len(),
        candidates: vec![
            product_candidate("这后续按", "zhe hou xu an", 15.9, 2),
            product_candidate("这候选", "zhe hou xuan", 13.2, 2),
        ],
        ..decoded
    };
    let selected =
        product_decode_candidates(&lexicon, "zhehouxuan", &ambiguous, 16).expect("ambiguous tiers");
    assert_eq!(
        selected
            .iter()
            .map(|choice| choice.candidate.term.as_str())
            .collect::<Vec<_>>(),
        ["这候选", "这", "着"]
    );

    let mut intact = product_candidate("中国我现金", "zhong guo wo xian jin", 20.0, 4);
    intact.terms = ["中国", "我", "现金"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    intact.term_pinyin = ["zhong guo", "wo", "xian jin"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut split = product_candidate("中国我西安金", "zhong guo wo xi an jin", 19.0, 5);
    split.terms = ["中国", "我", "西安金"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    split.term_pinyin = ["zhong guo", "wo", "xi an jin"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let boundary_family = CandidateResolution {
        consumed_input_bytes: "zhongguowoxianjin".len(),
        candidates: vec![intact, split],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let selected = product_decode_candidates(&lexicon, "zhongguowoxianjin", &boundary_family, 16)
        .expect("boundary family tiers");
    assert_eq!(selected[0].candidate.term, "中国我现金");
    assert!(
        selected
            .iter()
            .any(|choice| choice.candidate.term == "中国我西安金")
    );

    let mut lower_coverage = product_candidate(
        "中国人民银行法不报告",
        "zhong guo ren min yin hang fa bu bao gao",
        57.6,
        8,
    );
    lower_coverage.terms = ["中国人民银行法", "不报告"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    lower_coverage.term_pinyin = ["zhong guo ren min yin hang fa", "bu bao gao"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut full_coverage = product_candidate(
        "中国人民银行发布报告",
        "zhong guo ren min yin hang fa bu bao gao",
        57.3,
        10,
    );
    full_coverage.terms = ["中国人民银行", "发布报告"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    full_coverage.term_pinyin = ["zhong guo ren min yin hang", "fa bu bao gao"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let better_boundary = CandidateResolution {
        consumed_input_bytes: "zhongguorenminyinhangfabubaogao".len(),
        candidates: vec![lower_coverage, full_coverage],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let selected = product_decode_candidates(
        &lexicon,
        "zhongguorenminyinhangfabubaogao",
        &better_boundary,
        16,
    )
    .expect("higher-coverage boundary tiers");
    assert!(
        selected
            .iter()
            .any(|choice| choice.candidate.term == "中国人民银行发布报告")
    );
}

#[test]
fn product_decode_keeps_complete_word_alternates_before_single_character_fallbacks() {
    let entries = [
        ("附件", "fu jian", 500_480.0),
        ("福建", "fu jian", 500_297.0),
        ("工会", "gong hui", 9_999.0),
        ("公会", "gong hui", 8_888.0),
        ("附", "fu", 90_000.0),
        ("副", "fu", 80_000.0),
        ("服", "fu", 70_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&entries).expect("encode long word-alternate lexicon"),
    )
    .expect("open long word-alternate lexicon");
    let mut attachment_guild = product_candidate("附件公会", "fu jian gong hui", 15.39, 4);
    attachment_guild.terms = ["附件", "公会"].into_iter().map(str::to_owned).collect();
    attachment_guild.term_pinyin = ["fu jian", "gong hui"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut province_guild = product_candidate("福建公会", "fu jian gong hui", 15.38, 4);
    province_guild.terms = ["福建", "公会"].into_iter().map(str::to_owned).collect();
    province_guild.term_pinyin = ["fu jian", "gong hui"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut attachment_union = product_candidate("附件工会", "fu jian gong hui", 14.89, 4);
    attachment_union.terms = ["附件", "工会"].into_iter().map(str::to_owned).collect();
    attachment_union.term_pinyin = ["fu jian", "gong hui"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut province_union = product_candidate("福建工会", "fu jian gong hui", 14.88, 4);
    province_union.terms = ["福建", "工会"].into_iter().map(str::to_owned).collect();
    province_union.term_pinyin = ["fu jian", "gong hui"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let decoded = CandidateResolution {
        consumed_input_bytes: "fujiangonghui".len(),
        candidates: vec![
            attachment_guild,
            province_guild,
            attachment_union,
            province_union,
        ],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates(&lexicon, "fujiangonghui", &decoded, 16)
        .expect("long decoded word-alternate tiers");
    let terms = selected
        .iter()
        .map(|choice| choice.candidate.term.as_str())
        .collect::<Vec<_>>();

    assert_eq!(&terms[..2], &["附件公会", "福建工会"]);
    assert!(!terms.contains(&"福建公会"));
    assert!(!terms.contains(&"附件工会"));
    assert!(terms.iter().any(|term| *term == "附件"));
    assert!(terms.iter().any(|term| *term == "福建"));
    assert!(
        terms.iter().position(|term| *term == "副")
            > terms.iter().position(|term| *term == "福建工会")
    );
}

#[test]
fn contextual_pool_preserves_full_homophone_chains_before_product_truncation() {
    let mut acne_model = product_candidate("粉刺模型", "fen ci mo xing", 15.66, 4);
    acne_model.terms = ["粉刺", "模型"].into_iter().map(str::to_owned).collect();
    acne_model.term_pinyin = ["fen ci", "mo xing"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut tokenizer_model = product_candidate("分词模型", "fen ci mo xing", 14.60, 4);
    tokenizer_model.terms = ["分词", "模型"].into_iter().map(str::to_owned).collect();
    tokenizer_model.term_pinyin = ["fen ci", "mo xing"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut fragmented = product_candidate("分此模型", "fen ci mo xing", 14.70, 2);
    fragmented.terms = ["分", "此", "模型"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    fragmented.term_pinyin = ["fen", "ci", "mo xing"]
        .into_iter()
        .map(str::to_owned)
        .collect();

    let pool = contextual_full_candidate_pool(
        &[acne_model, fragmented, tokenizer_model],
        "fencimoxing",
        8,
    );
    assert_eq!(
        pool.iter()
            .map(|candidate| candidate.term.as_str())
            .collect::<Vec<_>>(),
        ["粉刺模型", "分词模型"]
    );
}

#[test]
fn contextual_pool_keeps_a_high_coverage_productive_split_for_real_context() {
    let (productive, complete) = split_particle_boundary_regression_candidates();
    let productive_id = productive.stable_id;
    let pool = contextual_full_candidate_pool(
        &[complete, productive],
        "jixuchigua",
        MAX_CONTEXTUAL_FULL_CANDIDATES,
    );

    assert_eq!(
        pool.iter()
            .map(|candidate| candidate.term.as_str())
            .collect::<Vec<_>>(),
        ["继续吃瓜", "继续持股啊"]
    );
    assert_eq!(
        select_recurrent_context_candidate(&pool, "前文已经选择过继续持股啊，接下来"),
        Some(productive_id)
    );
}

#[test]
fn product_decode_keeps_both_complete_split_boundaries_before_prefix_fallbacks() {
    let lexicon = split_particle_boundary_regression_lexicon();
    let (productive, complete) = split_particle_boundary_regression_candidates();
    let productive_id = productive.stable_id;
    let complete_id = complete.stable_id;
    let decoded = CandidateResolution {
        consumed_input_bytes: "jixuchigua".len(),
        candidates: vec![productive, complete],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let default_selected = product_decode_candidates_with_semantic_winner(
        &lexicon,
        "jixuchigua",
        &decoded,
        16,
        Some(complete_id),
        Some(productive_id),
        None,
    )
    .expect("less-fragmented complete boundary tiers");
    assert_eq!(
        default_selected
            .iter()
            .take(2)
            .map(|choice| choice.candidate.term.as_str())
            .collect::<Vec<_>>(),
        ["继续吃瓜", "继续持股啊"]
    );
    assert!(
        default_selected
            .iter()
            .take(2)
            .all(|choice| choice.consumed_input_bytes == "jixuchigua".len())
    );

    let contextual_selected = product_decode_candidates_with_semantic_winner(
        &lexicon,
        "jixuchigua",
        &decoded,
        16,
        Some(productive_id),
        Some(productive_id),
        None,
    )
    .expect("contextual productive split tiers");
    assert_eq!(
        contextual_selected
            .iter()
            .take(2)
            .map(|choice| choice.candidate.term.as_str())
            .collect::<Vec<_>>(),
        ["继续持股啊", "继续吃瓜"]
    );
}

#[test]
fn recurrent_context_selection_uses_surface_evidence_without_a_phrase_table() {
    let acne_model = product_candidate("粉刺模型", "fen ci mo xing", 15.66, 4);
    let tokenizer_model = product_candidate("分词模型", "fen ci mo xing", 14.60, 4);
    let candidates = [acne_model, tokenizer_model.clone()];

    assert_eq!(
        select_recurrent_context_candidate(
            &candidates,
            "现有的分词模型足够好吗？继续讨论输入法自带的",
        ),
        Some(tokenizer_model.stable_id)
    );
    assert_eq!(
        select_recurrent_context_candidate(&candidates, "医学图像里的粉刺模型"),
        None
    );
    assert_eq!(
        select_recurrent_context_candidate(&candidates, "没有出现过任何候选"),
        None
    );

    let repeated = |head: &str, stable_offset: f32| {
        let mut candidate = product_candidate(
            &format!("{head}着{head}着"),
            "shu zhe shu zhe",
            16.0 - stable_offset,
            0,
        );
        candidate.terms = [head, "着", head, "着"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        candidate.term_pinyin = ["shu", "zhe", "shu", "zhe"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        candidate
    };
    let familiar = repeated("熟", 0.0);
    let input = repeated("输", 1.0);
    assert_eq!(
        select_recurrent_context_candidate(
            &[familiar, input.clone()],
            "输入法总是出现各种莫名其妙的问题，要不就是",
        ),
        Some(input.stable_id)
    );
}

#[test]
fn product_decode_hides_equal_coverage_alternate_word_boundary_after_reranking() {
    let lexicon = product_selection_lexicon();
    let mut clear_say = product_candidate("清晰说", "qing xi shuo", 13.2, 2);
    clear_say.terms = ["清晰", "说"].into_iter().map(str::to_owned).collect();
    clear_say.term_pinyin = ["qing xi", "shuo"].into_iter().map(str::to_owned).collect();
    let mut please_explain = product_candidate("请细说", "qing xi shuo", 12.8, 2);
    please_explain.terms = ["请", "细说"].into_iter().map(str::to_owned).collect();
    please_explain.term_pinyin = ["qing", "xi shuo"].into_iter().map(str::to_owned).collect();
    let decoded = CandidateResolution {
        consumed_input_bytes: "qingxishuo".len(),
        candidates: vec![clear_say, please_explain],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates(&lexicon, "qingxishuo", &decoded, 16)
        .expect("short boundary tiers");
    let terms = selected
        .iter()
        .map(|choice| choice.candidate.term.as_str())
        .collect::<Vec<_>>();

    assert_eq!(terms[0], "清晰说");
    assert!(!terms.contains(&"请细说"));
}

#[test]
fn product_decode_tiers_keep_only_the_best_candidate_per_syllable_path() {
    let lexicon = product_selection_lexicon();
    let decoded = CandidateResolution {
        consumed_input_bytes: "xitongxuyaochongqi".len(),
        candidates: vec![
            product_candidate("系统需要重启", "xi tong xu yao chong qi", 24.4, 6),
            product_candidate("系统须要重启", "xi tong xu yao chong qi", 25.6, 6),
            product_candidate("系统需要充气", "xi tong xu yao chong qi", 25.9, 6),
        ],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates(&lexicon, "xitongxuyaochongqi", &decoded, 16)
        .expect("long decoded tiers");
    let terms = selected
        .iter()
        .map(|choice| choice.candidate.term.as_str())
        .collect::<Vec<_>>();

    assert_eq!(terms[0], "系统需要重启");
    assert!(!terms.contains(&"系统须要重启"));
    assert!(!terms.contains(&"系统需要充气"));
}

#[test]
fn product_decode_rejects_more_fragmented_long_alternate_boundary() {
    let lexicon = product_selection_lexicon();
    let mut preferred = product_candidate("无需重启机器", "wu xu chong qi ji qi", 24.1, 6);
    preferred.terms = ["无需", "重启机器"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    preferred.term_pinyin = ["wu xu", "chong qi ji qi"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut fragmented = product_candidate("无须重启极其", "wu xu chong qi ji qi", 25.9, 6);
    fragmented.terms = ["无须", "重启", "极其"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    fragmented.term_pinyin = ["wu xu", "chong qi", "ji qi"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let decoded = CandidateResolution {
        consumed_input_bytes: "wuxuchongqijiqi".len(),
        candidates: vec![preferred, fragmented],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates(&lexicon, "wuxuchongqijiqi", &decoded, 16)
        .expect("fragmented boundary tiers");
    let terms = selected
        .iter()
        .map(|choice| choice.candidate.term.as_str())
        .collect::<Vec<_>>();

    assert_eq!(terms[0], "无需重启机器");
    assert!(!terms.contains(&"无须重启极其"));
}

#[test]
fn product_decode_tiers_keep_a_full_phrase_and_partial_character_boundary() {
    let lexicon = product_selection_lexicon();
    let exact = CandidateResolution {
        consumed_input_bytes: "yuxiaxie".len(),
        candidates: vec![product_candidate("鱼虾蟹", "yu xia xie", 10_000.0, 3)],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let selected =
        product_decode_candidates(&lexicon, "yuxiaxie", &exact, 16).expect("phrase tiers");
    assert_eq!(selected[0].candidate.term, "鱼虾蟹");
    assert_eq!(selected[0].consumed_input_bytes, "yuxiaxie".len());
    assert!(
        selected.iter().any(
            |choice| choice.candidate.term == "鱼" && choice.consumed_input_bytes == "yu".len()
        )
    );
}

#[test]
fn reported_gerenxiang_exact_phrase_keeps_its_real_prefix_word_selectable() {
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(
            &[
                ("个人想", "ge ren xiang", 300_000.0),
                ("个人", "ge ren", 2_000_000.0),
                ("各人", "ge ren", 100_000.0),
                ("歌人", "ge ren", 100.0),
                ("个", "ge", 1_000_000.0),
                ("各", "ge", 500_000.0),
                ("哥", "ge", 400_000.0),
                ("人", "ren", 900_000.0),
                ("想", "xiang", 800_000.0),
                ("向", "xiang", 700_000.0),
            ]
            .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight,
            }),
        )
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let exact = |raw: &str, term: &str, pinyin: &str, correction_count| CandidateResolution {
        consumed_input_bytes: raw.len(),
        candidates: vec![product_candidate(
            term,
            pinyin,
            300_000.0,
            pinyin.split_ascii_whitespace().count(),
        )],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count,
    };
    let rows = |raw: &str, resolution: &CandidateResolution| {
        product_decode_candidates(&lexicon, raw, resolution, 16)
            .expect("exact tiers")
            .into_iter()
            .map(|choice| (choice.candidate.term, choice.consumed_input_bytes))
            .collect::<Vec<_>>()
    };

    // The whole exact phrase, the real word it starts with, then the leading characters of the
    // first syllable fill the page; the homophone word 各人 follows it.
    let selected = rows(
        "gerenxiang",
        &exact("gerenxiang", "个人想", "ge ren xiang", 0),
    );
    assert_eq!(
        selected[..6],
        [
            ("个人想".to_owned(), "gerenxiang".len()),
            ("个人".to_owned(), "geren".len()),
            ("个".to_owned(), "ge".len()),
            ("各".to_owned(), "ge".len()),
            ("哥".to_owned(), "ge".len()),
            ("各人".to_owned(), "geren".len()),
        ]
    );
    assert!(selected.iter().all(|(term, _)| term != "歌人"));

    // A two-syllable word has no shorter real word, and a corrected reading keeps its own tiers.
    let two = rows("geren", &exact("geren", "个人", "ge ren", 0));
    assert!(
        two.iter()
            .filter(|(_, consumed)| *consumed < "geren".len())
            .all(|(term, _)| term.chars().count() == 1)
    );
    let corrected = rows(
        "gerenxiang",
        &exact("gerenxiang", "个人想", "ge ren xiang", 1),
    );
    assert!(corrected.iter().all(|(term, _)| term != "个人"));
}

#[test]
fn exact_phrase_prefix_words_leave_the_first_page_to_leading_characters() {
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(
            &[
                ("他回家", "ta hui jia", 60_000.0),
                ("它回家", "ta hui jia", 55_000.0),
                ("他会", "ta hui", 237_000.0),
                ("他回", "ta hui", 42_000.0),
                ("他", "ta", 17_000_000.0),
                ("她", "ta", 7_800_000.0),
                ("它", "ta", 1_300_000.0),
                ("塔", "ta", 170_000.0),
                ("回家", "hui jia", 500_000.0),
            ]
            .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight,
            }),
        )
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let exact = CandidateResolution {
        consumed_input_bytes: "tahuijia".len(),
        candidates: vec![
            product_candidate("他回家", "ta hui jia", 60_000.0, 3),
            product_candidate("它回家", "ta hui jia", 55_000.0, 3),
        ],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let selected = product_decode_candidates(&lexicon, "tahuijia", &exact, 16)
        .expect("exact tiers")
        .into_iter()
        .map(|choice| choice.candidate.term)
        .collect::<Vec<_>>();
    // Two complete rows leave the first page to 他/她/它; the prefix words come right after it.
    assert_eq!(selected[..5], ["他回家", "它回家", "他", "她", "它"]);
    let fragment = Lexicon::from_bytes(
        ime_lexicon::encode(
            &[
                ("来分享", "lai fen xiang", 90_000.0),
                ("来分", "lai fen", 3_490.0),
                ("来", "lai", 5_000_000.0),
                ("莱", "lai", 90_000.0),
                ("赖", "lai", 80_000.0),
            ]
            .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight,
            }),
        )
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let share = CandidateResolution {
        consumed_input_bytes: "laifenxiang".len(),
        candidates: vec![product_candidate("来分享", "lai fen xiang", 90_000.0, 3)],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let rows = product_decode_candidates(&fragment, "laifenxiang", &share, 16)
        .expect("exact tiers")
        .into_iter()
        .map(|choice| choice.candidate.term)
        .collect::<Vec<_>>();
    // The weak fragment 来分 stays selectable after the leading characters.
    assert_eq!(rows[..4], ["来分享", "来", "莱", "赖"]);
    assert_eq!(rows[4], "来分", "{rows:?}");
    let after = &selected[5..];
    assert!(
        after.contains(&"他回".to_owned()) && after.contains(&"他会".to_owned()),
        "{selected:?}"
    );
}

#[test]
fn product_decode_tiers_put_the_longest_real_prefix_after_the_whole_sentence() {
    let lexicon = product_selection_lexicon();
    let decoded = CandidateResolution {
        consumed_input_bytes: "butongdemao".len(),
        candidates: vec![product_candidate("不同的毛", "bu tong de mao", 20.0, 4)],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates(&lexicon, "butongdemao", &decoded, 16)
        .expect("longest decoded prefix tier");
    assert_eq!(selected[0].candidate.term, "不同的毛");
    assert_eq!(selected[1].candidate.term, "不同的");
    assert_eq!(selected[1].consumed_input_bytes, "butongde".len());
    assert_eq!(selected[2].candidate.term, "不同");
    assert_eq!(selected[2].consumed_input_bytes, "butong".len());
}

#[test]
fn product_decode_does_not_replace_a_negated_predicate_frame_with_false_long_words() {
    let lexicon = product_selection_lexicon();
    let mut intended = product_candidate("不组装了", "bu zu zhuang le", 18.6, 2);
    intended.terms = ["不", "组装", "了"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    intended.term_pinyin = ["bu", "zu zhuang", "le"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut false_long_words = product_candidate("不足装了", "bu zu zhuang le", 16.1, 4);
    false_long_words.terms = ["不足", "装了"].into_iter().map(str::to_owned).collect();
    false_long_words.term_pinyin = ["bu zu", "zhuang le"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let decoded = CandidateResolution {
        consumed_input_bytes: "buzuzhuangle".len(),
        candidates: vec![intended, false_long_words],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates(&lexicon, "buzuzhuangle", &decoded, 16)
        .expect("negated predicate product tiers");
    assert_eq!(selected[0].candidate.term, "不组装了");
    assert!(
        selected
            .iter()
            .all(|choice| choice.candidate.term != "不足装了")
    );
}

#[test]
fn product_decode_keeps_subject_predicate_particle_before_false_long_word() {
    let entries = [
        ("我", "wo", 10_000_000.0),
        ("握", "wo", 100_000.0),
        ("窝", "wo", 90_000.0),
        ("卧", "wo", 80_000.0),
        ("满意", "man yi", 100_000.0),
        ("满意了", "man yi le", 90_000.0),
        ("了", "le", 3_000_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&entries).expect("encode subject-predicate particle lexicon"),
    )
    .expect("open subject-predicate particle lexicon");
    let mut intended = product_candidate("我满意了", "wo man yi le", 19.38, 2);
    intended.terms = ["我", "满意", "了"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    intended.term_pinyin = ["wo", "man yi", "le"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut false_long_word = product_candidate("握满意了", "wo man yi le", 14.92, 3);
    false_long_word.terms = ["握", "满意了"].into_iter().map(str::to_owned).collect();
    false_long_word.term_pinyin = ["wo", "man yi le"].into_iter().map(str::to_owned).collect();
    let decoded = CandidateResolution {
        consumed_input_bytes: "womanyile".len(),
        candidates: vec![intended, false_long_word],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates(&lexicon, "womanyile", &decoded, 16)
        .expect("subject predicate particle tiers");
    assert_eq!(selected[0].candidate.term, "我满意了");
    assert!(
        selected
            .iter()
            .all(|choice| choice.candidate.term != "握满意了")
    );
}

#[test]
fn product_decode_keeps_relation_noun_particle_before_short_false_chain() {
    let entries = [
        ("属于", "shu yu", 500_000.0),
        ("术语", "shu yu", 400_000.0),
        ("少数人", "shao shu ren", 300_000.0),
        ("的", "de", 3_000_000.0),
        ("属", "shu", 90_000.0),
        ("术", "shu", 80_000.0),
        ("书", "shu", 70_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&entries).expect("encode relation particle lexicon"),
    )
    .expect("open relation particle lexicon");
    let mut false_short_chain = product_candidate("术语少数人", "shu yu shao shu ren", 19.14, 5);
    false_short_chain.terms = ["术语", "少数人"].into_iter().map(str::to_owned).collect();
    false_short_chain.term_pinyin = ["shu yu", "shao shu ren"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut intended = product_candidate("属于少数人的", "shu yu shao shu ren de", 18.87, 5);
    intended.terms = ["属于", "少数人", "的"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    intended.term_pinyin = ["shu yu", "shao shu ren", "de"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let decoded = CandidateResolution {
        consumed_input_bytes: "shuyushaoshurende".len(),
        candidates: vec![false_short_chain, intended],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates(&lexicon, "shuyushaoshurende", &decoded, 16)
        .expect("relation noun particle tiers");
    assert_eq!(selected[0].candidate.term, "属于少数人的");
    assert!(
        selected
            .iter()
            .all(|choice| choice.candidate.term != "术语少数人")
    );
}

#[test]
fn product_decode_protects_decoder_productive_suffix_from_semantic_head_substitution() {
    let entries = [
        ("属于", "shu yu", 500_000.0),
        ("术语", "shu yu", 400_000.0),
        ("少数人", "shao shu ren", 300_000.0),
        ("的", "de", 3_000_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&entries).expect("encode semantic head-substitution lexicon"),
    )
    .expect("open semantic head-substitution lexicon");
    let mut decoder = product_candidate("属于少数人的", "shu yu shao shu ren de", 29.86, 5);
    decoder.terms = ["属于", "少数人", "的"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    decoder.term_pinyin = ["shu yu", "shao shu ren", "de"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut semantic_substitution =
        product_candidate("术语少数人的", "shu yu shao shu ren de", 28.50, 5);
    semantic_substitution.terms = ["术语", "少数人", "的"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    semantic_substitution.term_pinyin = ["shu yu", "shao shu ren", "de"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let decoder_id = decoder.stable_id;
    let semantic_id = semantic_substitution.stable_id;
    let decoded = CandidateResolution {
        consumed_input_bytes: "shuyushaoshurende".len(),
        candidates: vec![semantic_substitution, decoder],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates_with_semantic_winner(
        &lexicon,
        "shuyushaoshurende",
        &decoded,
        16,
        Some(semantic_id),
        Some(decoder_id),
        None,
    )
    .expect("semantic head-substitution tiers");
    assert_eq!(selected[0].candidate.term, "属于少数人的");
    assert!(
        selected
            .iter()
            .all(|choice| choice.candidate.term != "术语少数人的")
    );
}

#[test]
fn product_decode_prefers_complete_multiword_chain_before_loose_copula_frame() {
    let entries = [
        ("这种", "zhe zhong", 500_000.0),
        ("解释", "jie shi", 400_000.0),
        ("中介", "zhong jie", 300_000.0),
        ("是", "shi", 3_000_000.0),
        ("这", "zhe", 2_000_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon =
        Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode complete-chain lexicon"))
            .expect("open complete-chain lexicon");
    let mut loose_copula = product_candidate("这中介是", "zhe zhong jie shi", 18.74, 2);
    loose_copula.terms = ["这", "中介", "是"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    loose_copula.term_pinyin = ["zhe", "zhong jie", "shi"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut complete_chain = product_candidate("这种解释", "zhe zhong jie shi", 18.25, 4);
    complete_chain.terms = ["这种", "解释"].into_iter().map(str::to_owned).collect();
    complete_chain.term_pinyin = ["zhe zhong", "jie shi"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let decoded = CandidateResolution {
        consumed_input_bytes: "zhezhongjieshi".len(),
        candidates: vec![loose_copula, complete_chain],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates(&lexicon, "zhezhongjieshi", &decoded, 16)
        .expect("complete-chain product tiers");
    assert_eq!(selected[0].candidate.term, "这种解释");
    assert!(
        selected
            .iter()
            .all(|choice| choice.candidate.term != "这中介是")
    );
}

#[test]
fn product_decode_keeps_strong_long_anchor_before_unrelated_complete_chain() {
    let entries = [
        ("全选", "quan xuan", 500_000.0),
        ("选拔", "xuan ba", 400_000.0),
        ("出来", "chu lai", 300_000.0),
        ("拔出来", "ba chu lai", 200_000.0),
        ("扒出来", "ba chu lai", 100_000.0),
        ("全", "quan", 90_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon =
        Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode long-anchor lexicon"))
            .expect("open long-anchor lexicon");
    let mut intended = product_candidate("全选拔出来", "quan xuan ba chu lai", 20.04, 4);
    intended.lexical_coverage.total_syllables = 5;
    intended.terms = ["全", "选拔", "出来"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    intended.term_pinyin = ["quan", "xuan ba", "chu lai"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut same_surface_complete =
        product_candidate("全选拔出来", "quan xuan ba chu lai", 19.24, 5);
    same_surface_complete.terms = ["全选", "拔出来"].into_iter().map(str::to_owned).collect();
    same_surface_complete.term_pinyin = ["quan xuan", "ba chu lai"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut unrelated_complete = product_candidate("全选扒出来", "quan xuan ba chu lai", 18.56, 5);
    unrelated_complete.terms = ["全选", "扒出来"].into_iter().map(str::to_owned).collect();
    unrelated_complete.term_pinyin = ["quan xuan", "ba chu lai"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut nonterminal_particle =
        product_candidate("全选吧出来", "quan xuan ba chu lai", 18.14, 4);
    nonterminal_particle.lexical_coverage.total_syllables = 5;
    nonterminal_particle.terms = ["全选", "吧", "出来"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    nonterminal_particle.term_pinyin = ["quan xuan", "ba", "chu lai"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let decoded = CandidateResolution {
        consumed_input_bytes: "quanxuanbachulai".len(),
        candidates: vec![
            intended,
            same_surface_complete,
            unrelated_complete,
            nonterminal_particle,
        ],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates(&lexicon, "quanxuanbachulai", &decoded, 16)
        .expect("long-anchor product tiers");
    assert_eq!(selected[0].candidate.term, "全选拔出来");
    assert!(
        selected
            .iter()
            .all(|choice| choice.candidate.term != "全选扒出来")
    );
    assert!(
        selected
            .iter()
            .all(|choice| choice.candidate.term != "全选吧出来")
    );
}

#[test]
fn product_decode_uses_composition_end_evidence_for_one_complete_homophone_alternate() {
    let lexicon = product_selection_lexicon();
    let index = EndBoundaryIndex::from_counts([
        (
            '毛',
            cnime_ftrl::EndBoundaryCounts {
                standalone: 6_366,
                continuation_start: 9_697,
            },
        ),
        (
            '猫',
            cnime_ftrl::EndBoundaryCounts {
                standalone: 3_785,
                continuation_start: 1_536,
            },
        ),
        (
            '冒',
            cnime_ftrl::EndBoundaryCounts {
                standalone: 9_280,
                continuation_start: 10_293,
            },
        ),
        (
            '貌',
            cnime_ftrl::EndBoundaryCounts {
                standalone: 107,
                continuation_start: 1_206,
            },
        ),
    ]);
    let candidate = |term: &str, weight: f32| {
        let mut candidate = product_candidate(term, "bu tong de mao", weight, 3);
        candidate.terms = vec![
            "不同".to_owned(),
            "的".to_owned(),
            term.chars().last().unwrap().to_string(),
        ];
        candidate.term_pinyin = ["bu tong", "de", "mao"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        candidate
    };
    let decoded = CandidateResolution {
        consumed_input_bytes: "butongdemao".len(),
        candidates: vec![
            candidate("不同的毛", 18.183_762),
            candidate("不同的冒", 17.586_803),
            candidate("不同的貌", 17.137_314),
            candidate("不同的猫", 16.952_934),
        ],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates_with_semantic_winner(
        &lexicon,
        "butongdemao",
        &decoded,
        16,
        None,
        None,
        Some(&index),
    )
    .expect("composition-end candidate tiers");

    assert_eq!(selected[0].candidate.term, "不同的毛");
    assert_eq!(selected[1].candidate.term, "不同的猫");
    assert_eq!(selected[2].candidate.term, "不同的");
    assert!(
        selected
            .iter()
            .all(|choice| choice.candidate.term != "不同的冒")
    );
    assert!(
        selected
            .iter()
            .all(|choice| choice.candidate.term != "不同的貌")
    );
}

#[test]
fn product_decode_rejects_a_rare_head_substitution_with_the_same_sentence_particle() {
    let entries = [
        ("全选", "quan xuan", 30_540.0),
        ("铨选", "quan xuan", 4_701.8),
        ("吧", "ba", 2_403_165.0),
        ("把", "ba", 3_798_288.0),
        ("全", "quan", 1_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon =
        Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode particle lexicon"))
            .expect("open particle lexicon");
    let index = EndBoundaryIndex::from_counts([
        (
            '吧',
            cnime_ftrl::EndBoundaryCounts {
                standalone: 1_000,
                continuation_start: 10,
            },
        ),
        (
            '把',
            cnime_ftrl::EndBoundaryCounts {
                standalone: 1_000,
                continuation_start: 10,
            },
        ),
    ]);
    let candidate = |term: &str, head: &str, weight: f32| {
        let mut candidate = product_candidate(term, "quan xuan ba", weight, 2);
        candidate.terms = [head, "吧"].into_iter().map(str::to_owned).collect();
        candidate.term_pinyin = ["quan xuan", "ba"].into_iter().map(str::to_owned).collect();
        candidate
    };
    let decoded = CandidateResolution {
        consumed_input_bytes: "quanxuanba".len(),
        candidates: vec![
            candidate("全选吧", "全选", 11.019_091),
            candidate("全选把", "全选", 9.476_854),
            candidate("铨选吧", "铨选", 9.148_001),
        ],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates_with_semantic_winner(
        &lexicon,
        "quanxuanba",
        &decoded,
        16,
        None,
        None,
        Some(&index),
    )
    .expect("particle candidate tiers");
    let terms = selected
        .iter()
        .map(|choice| choice.candidate.term.as_str())
        .collect::<Vec<_>>();

    assert_eq!(terms[0], "全选吧");
    assert!(terms.contains(&"全选"));
    assert!(!terms.contains(&"全选把"));
    assert!(!terms.contains(&"铨选吧"));
    assert!(!terms.contains(&"铨选"));
}

#[test]
fn primary_keeps_supported_leading_homophone_in_a_vacant_complete_slot() {
    let entries = [
        ("一开", "yi kai", 22_235.0),
        ("已开", "yi kai", 66_495.0),
        ("以开", "yi kai", 100.0),
        ("开奖", "kai jiang", 10_000.0),
        ("开讲", "kai jiang", 8_000.0),
        ("一", "yi", 10_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
    let candidate = |head: &str, middle: &str, score: f32| {
        let mut value =
            product_candidate(&format!("{head}{middle}的"), "yi kai jiang de", score, 2);
        value.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
        value.terms = [head, middle, "的"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        value.term_pinyin = ["yi", "kai jiang", "de"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        value
    };
    let target = candidate("已", "开奖", 16.54);
    let decoded = CandidateResolution {
        consumed_input_bytes: "yikaijiangde".len(),
        candidates: vec![
            candidate("一", "开奖", 18.79),
            candidate("以", "开奖", 17.10),
            candidate("一", "开讲", 16.73),
            target.clone(),
        ],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let selected =
        baseline_product_candidates(&lexicon, "yikaijiangde", &decoded, 16, false).unwrap();
    assert_eq!(
        selected
            .iter()
            .take(3)
            .map(|c| c.candidate.term.as_str())
            .collect::<Vec<_>>(),
        ["一开奖的", "一开讲的", "已开奖的"]
    );
    assert_eq!(selected[2].candidate, target);
    assert_eq!(selected[2].consumed_input_bytes, 12);
    assert!(
        selected
            .iter()
            .any(|c| c.candidate.term == "一开" && c.consumed_input_bytes == 5)
    );
}

#[test]
fn leading_homophone_recall_requires_prefix_evidence_and_preserves_existing_slots() {
    let lexicon = |support| {
        let entries = [("再发", 100.0), ("在发", support)]
            .into_iter()
            .map(|(term, weight)| ime_lexicon::SourceEntry {
                term: term.into(),
                pinyin: "zai fa".into(),
                weight,
            })
            .collect::<Vec<_>>();
        Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap()
    };
    let path = |head: &str, score| {
        let mut value = product_candidate(&format!("{head}发布的"), "zai fa bu de", score, 2);
        value.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
        value.terms = [head, "发布", "的"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        value.term_pinyin = ["zai", "fa bu", "de"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        value
    };
    let raw = "zaifabude";
    let base = path("再", 20.0);
    let alternate = path("在", 18.0);
    let resolution = CandidateResolution {
        consumed_input_bytes: raw.len(),
        candidates: vec![base.clone(), alternate.clone()],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let initial = vec![
        ProductDecodeCandidate {
            candidate: base,
            consumed_input_bytes: raw.len(),
        },
        ProductDecodeCandidate {
            candidate: product_candidate("再发", "zai fa", 100.0, 2),
            consumed_input_bytes: 5,
        },
    ];
    let identity = |choices: &[ProductDecodeCandidate]| {
        choices
            .iter()
            .map(|c| (c.candidate.clone(), c.consumed_input_bytes))
            .collect::<Vec<_>>()
    };
    let mut output = initial.clone();
    append_supported_leading_homophone(&lexicon(1_000.0), raw, &resolution, 16, &mut output)
        .unwrap();
    assert_eq!(output[1].candidate, alternate);
    assert_eq!(output[1].consumed_input_bytes, raw.len());
    output.remove(1);
    assert_eq!(identity(&output), identity(&initial));

    for scenario in [
        "full-homepage",
        "limit",
        "corrected",
        "partial",
        "exact",
        "recall-only",
        "large-gap",
        "changed-tail",
        "weak-prefix",
        "no-prefix",
        "long-chain",
    ] {
        let mut decoded = resolution.clone();
        let mut choices = initial.clone();
        let mut limit = 16;
        let mut support = 1_000.0;
        match scenario {
            "full-homepage" => {
                choices.insert(
                    1,
                    ProductDecodeCandidate {
                        candidate: path("载", 19.0),
                        consumed_input_bytes: raw.len(),
                    },
                );
                choices.insert(
                    2,
                    ProductDecodeCandidate {
                        candidate: path("栽", 18.5),
                        consumed_input_bytes: raw.len(),
                    },
                );
            }
            "limit" => limit = choices.len(),
            "corrected" => decoded.correction_count = 1,
            "partial" => decoded.consumed_input_bytes -= 1,
            "exact" => decoded.kind = CandidateResolutionKind::Exact,
            "recall-only" => decoded.candidates[1].source_role = LexiconLayerRole::RecallOnly,
            "large-gap" => decoded.candidates[1].weight = 17.0,
            "changed-tail" => {
                decoded.candidates[1].terms[2] = "地".into();
                decoded.candidates[1].term = "在发布地".into();
            }
            "weak-prefix" => support = 50.0,
            "no-prefix" => support = 1.0,
            "long-chain" => {
                for value in &mut decoded.candidates {
                    value.term.push('话');
                    value.pinyin.push_str(" hua");
                    value.terms.push("话".into());
                    value.term_pinyin.push("hua".into());
                    value.lexical_coverage.total_syllables += 1;
                }
                choices[0].candidate = decoded.candidates[0].clone();
                let long_raw = format!("{raw}hua");
                decoded.consumed_input_bytes = long_raw.len();
                choices[0].consumed_input_bytes = long_raw.len();
                let before = identity(&choices);
                append_supported_leading_homophone(
                    &lexicon(support),
                    &long_raw,
                    &decoded,
                    limit,
                    &mut choices,
                )
                .unwrap();
                assert_eq!(identity(&choices), before, "{scenario}");
                continue;
            }
            _ => unreachable!(),
        }
        let before = identity(&choices);
        append_supported_leading_homophone(&lexicon(support), raw, &decoded, limit, &mut choices)
            .unwrap();
        assert_eq!(identity(&choices), before, "{scenario}");
    }
}

#[test]
fn product_decode_tiers_prefer_coherent_full_decode_over_unrelated_completion() {
    let lexicon = product_selection_lexicon();
    let decoded = CandidateResolution {
        consumed_input_bytes: "qinggaizao".len(),
        candidates: vec![product_candidate("请改造", "qing gai zao", 20.0, 2)],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let selected = product_decode_candidates(&lexicon, "qinggaizao", &decoded, 16)
        .expect("coherent request tiers");
    assert_eq!(selected[0].candidate.term, "请改造");
    assert_eq!(selected[0].consumed_input_bytes, "qinggaizao".len());
    assert!(
        !selected
            .iter()
            .any(|choice| choice.candidate.term == "请盖章")
    );
    assert!(
        selected
            .iter()
            .any(|choice| choice.candidate.term == "请"
                && choice.consumed_input_bytes == "qing".len())
    );
}

#[test]
fn product_decode_keeps_the_original_decoder_winner_after_semantic_resegmentation() {
    let lexicon = product_selection_lexicon();
    let mut semantic = product_candidate("这只表", "zhe zhi biao", 10.48, 2);
    semantic.terms = ["这只", "表"].into_iter().map(str::to_owned).collect();
    semantic.term_pinyin = ["zhe zhi", "biao"].into_iter().map(str::to_owned).collect();
    let mut decoder = product_candidate("这指标", "zhe zhi biao", 13.81, 2);
    decoder.terms = ["这", "指标"].into_iter().map(str::to_owned).collect();
    decoder.term_pinyin = ["zhe", "zhi biao"].into_iter().map(str::to_owned).collect();
    let semantic_id = semantic.stable_id;
    let decoder_id = decoder.stable_id;
    let decoded = CandidateResolution {
        consumed_input_bytes: "zhezhibiao".len(),
        candidates: vec![semantic, decoder],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected = product_decode_candidates_with_semantic_winner(
        &lexicon,
        "zhezhibiao",
        &decoded,
        16,
        Some(semantic_id),
        Some(decoder_id),
        None,
    )
    .expect("protected decoder winner");
    let terms = selected
        .iter()
        .map(|choice| choice.candidate.term.as_str())
        .collect::<Vec<_>>();

    assert_eq!(terms[0], "这只表");
    assert_eq!(terms[1], "这指标");

    let mut weaker_original = decoded.clone();
    weaker_original.candidates[1]
        .lexical_coverage
        .covered_syllables = 1;
    let selected = product_decode_candidates_with_semantic_winner(
        &lexicon,
        "zhezhibiao",
        &weaker_original,
        16,
        Some(semantic_id),
        Some(decoder_id),
        None,
    )
    .expect("weaker decoder winner");
    assert!(
        selected
            .iter()
            .all(|choice| choice.candidate.term != "这指标")
    );

    let mut small_base_gap = decoded.clone();
    small_base_gap.candidates[1].weight = 11.0;
    let selected = product_decode_candidates_with_semantic_winner(
        &lexicon,
        "zhezhibiao",
        &small_base_gap,
        16,
        Some(semantic_id),
        Some(decoder_id),
        None,
    )
    .expect("small base gap");
    assert!(
        selected
            .iter()
            .all(|choice| choice.candidate.term != "这指标")
    );
}

#[test]
fn product_decode_keeps_same_boundary_final_single_tail_alternates() {
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&[
            ime_lexicon::SourceEntry {
                term: "多少".to_owned(),
                pinyin: "duo shao".to_owned(),
                weight: 100_000.0,
            },
            ime_lexicon::SourceEntry {
                term: "多".to_owned(),
                pinyin: "duo".to_owned(),
                weight: 50_000.0,
            },
            ime_lexicon::SourceEntry {
                term: "少".to_owned(),
                pinyin: "shao".to_owned(),
                weight: 40_000.0,
            },
            ime_lexicon::SourceEntry {
                term: "住".to_owned(),
                pinyin: "zhu".to_owned(),
                weight: 30_000.0,
            },
        ])
        .expect("encode same-boundary tail lexicon"),
    )
    .expect("open same-boundary tail lexicon");
    let candidate = |term: &str, weight: f32| {
        let mut candidate = product_candidate(term, "duo shao zhu", weight, 2);
        let tail = term.chars().last().expect("test term has a tail");
        candidate.terms = vec!["多少".to_owned(), tail.to_string()];
        candidate.term_pinyin = vec!["duo shao".to_owned(), "zhu".to_owned()];
        candidate
    };
    let decoded = CandidateResolution {
        consumed_input_bytes: "duoshaozhu".len(),
        candidates: vec![
            candidate("多少住", 11.68),
            candidate("多少主", 11.08),
            candidate("多少注", 10.39),
            candidate("多少助", 10.02),
        ],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    let selected =
        product_decode_candidates(&lexicon, "duoshaozhu", &decoded, 16).expect("decoded tiers");
    let terms = selected
        .iter()
        .map(|choice| choice.candidate.term.as_str())
        .collect::<Vec<_>>();

    assert_eq!(terms[0], "多少住");
    assert!(terms.contains(&"多少注"));
    assert!(!terms.contains(&"多少桌"));
}

#[test]
fn product_decode_tiers_drop_low_score_same_boundary_word_salad() {
    let lexicon = product_selection_lexicon();
    let decoded = CandidateResolution {
        consumed_input_bytes: "qinggaizao".len(),
        candidates: vec![
            product_candidate("请改造", "qing gai zao", 13.086, 3),
            product_candidate("轻改造", "qing gai zao", 11.481, 3),
            product_candidate("清改造", "qing gai zao", 11.389, 3),
            product_candidate("青改造", "qing gai zao", 11.200, 3),
            product_candidate("情改造", "qing gai zao", 11.000, 3),
        ],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let selected = product_decode_candidates(&lexicon, "qinggaizao", &decoded, 16)
        .expect("compressed decoded tiers");
    let terms = selected
        .iter()
        .map(|choice| choice.candidate.term.as_str())
        .collect::<Vec<_>>();
    assert_eq!(terms[0], "请改造");
    assert!(!terms.contains(&"轻改造"));
    assert!(!terms.contains(&"清改造"));
    assert!(!terms.contains(&"青改造"));
    assert!(!terms.contains(&"情改造"));
    assert!(terms.contains(&"请"));
}

#[test]
fn exact_context_ranking_promotes_a_trained_next_character() {
    let mut rows = Vec::new();
    for repetition in 0..24 {
        for (context, target) in [("这明显不是", "词"), ("事情到此", "此")] {
            for (rank, candidate) in ["此", "词"].into_iter().enumerate() {
                rows.push(Row {
                    case_id: format!("{target}-{repetition}"),
                    split: "train".to_owned(),
                    domain: "unknown".to_owned(),
                    source_group: "phrase-boundary-fixture".to_owned(),
                    context: context.to_owned(),
                    pinyin: "ci".to_owned(),
                    target: target.to_owned(),
                    candidate: candidate.to_owned(),
                    stable_id: (rank + 1) as u64,
                    base_weight: 1.0,
                    base_rank: rank + 1,
                    source_class: "synthetic".to_owned(),
                    input_mode: "exact".to_owned(),
                    correction_kind: "none".to_owned(),
                    correction_cost: 0,
                    correction_count: 0,
                    segment_count: 1,
                    ngram_scores: [0.0; 5],
                });
            }
        }
    }
    let (ranker, _) = train(
        &rows,
        &FtrlConfig {
            dimension: 1 << 14,
            epochs: 24,
            l1: 0.0,
            ..FtrlConfig::default()
        },
    )
    .expect("train exact-context fixture");
    let mut resolution = CandidateResolution {
        consumed_input_bytes: 2,
        candidates: vec![
            product_candidate("此", "ci", 100.0, 1),
            product_candidate("词", "ci", 8.0, 1),
        ],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let context_index = ExactContextIndex::from_phrases(["不是词"]);
    rerank_exact_context(
        &ranker,
        None,
        Some(&context_index),
        "很多都不是",
        "ci",
        &mut resolution,
    );
    assert_eq!(resolution.candidates[0].term, "词");

    // The same real reranker must now affect only the comparison column.
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&[
            ime_lexicon::SourceEntry {
                term: "此".into(),
                pinyin: "ci".into(),
                weight: 100.0,
            },
            ime_lexicon::SourceEntry {
                term: "词".into(),
                pinyin: "ci".into(),
                weight: 8.0,
            },
        ])
        .unwrap(),
    )
    .unwrap();
    let request = DecodeRequestPayload {
        context_epoch: 3,
        deadline_ms: 45,
        max_candidates: 16,
        raw_pinyin: "ci".into(),
        left_context: "很多都不是".into(),
        converted_prefix: String::new(),
        right_context: String::new(),
        document_right_context: String::new(),
        expected_engine_generation_id: None,
    };
    let frame = Frame::new_with_minor(
        PROTOCOL_MINOR,
        MessageKind::DecodeRequest,
        request.encode().unwrap(),
        7,
        1,
        11,
        13,
    )
    .unwrap();
    let response = process_decode_request(
        &frame,
        7,
        PROTOCOL_MINOR,
        &lexicon,
        None,
        &mut IncrementalDecoder::default(),
        DecodeModels {
            exact_context_ranker: Some(&ranker),
            exact_context_index: Some(&context_index),
            ..DecodeModels::empty([1; 32])
        },
    )
    .unwrap();
    let response = DecodeResponsePayload::decode(&response.payload).unwrap();
    assert_eq!(
        response.candidates[0].text, "此",
        "trained context must not rewrite the primary list"
    );
    let preview = response.rerank_preview.unwrap();
    assert_eq!(preview.candidates[0].text, "词");
    assert_eq!(preview.primary_ranks[0], 2);

    let mut unindexed = CandidateResolution {
        consumed_input_bytes: 2,
        candidates: vec![
            product_candidate("此", "ci", 100.0, 1),
            product_candidate("词", "ci", 8.0, 1),
        ],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    rerank_exact_context(&ranker, None, None, "很多都不是", "ci", &mut unindexed);
    assert_eq!(unindexed.candidates[0].term, "此");
}

#[test]
fn exact_context_guard_uses_conditional_gain_without_a_phrase_index() {
    let candidates = vec![
        product_candidate("甲词", "jia ci", 12_640.0, 2),
        product_candidate("乙词", "jia ci", 6_845.0, 2),
        product_candidate("丙词", "jia ci", 6_280.0, 2),
    ];
    assert_eq!(
        select_contextual_exact_guard_from_evidence(
            &candidates,
            &[
                Some(ContextualExactGuardEvidence {
                    gain: 0.02,
                    guard_probability: 0.29,
                    primary_probability: 0.014,
                }),
                Some(ContextualExactGuardEvidence {
                    gain: 0.37,
                    guard_probability: 0.38,
                    primary_probability: 0.016,
                }),
                Some(ContextualExactGuardEvidence {
                    gain: 0.01,
                    guard_probability: 0.20,
                    primary_probability: 0.010,
                }),
            ],
        ),
        Some(1)
    );
    assert_eq!(
        select_contextual_exact_guard_from_evidence(
            &candidates,
            &[
                Some(ContextualExactGuardEvidence {
                    gain: -0.34,
                    guard_probability: 0.33,
                    primary_probability: 0.066,
                }),
                Some(ContextualExactGuardEvidence {
                    gain: 0.45,
                    guard_probability: 0.10,
                    primary_probability: 0.017,
                }),
                Some(ContextualExactGuardEvidence {
                    gain: 0.01,
                    guard_probability: 0.20,
                    primary_probability: 0.010,
                }),
            ],
        ),
        None
    );
}

#[test]
fn exact_context_guard_compares_frequency_and_composition_on_one_log_scale() {
    let direct = product_candidate("甲乙丙", "jia yi bing", 5000.0, 3);
    let mut composed = product_candidate("甲已丙", "jia yi bing", 0.0, 2);
    composed.weight = direct.base_log_score() as f32 - 0.5;
    composed.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
    let evidence = [
        Some(ContextualExactGuardEvidence {
            gain: 0.0,
            guard_probability: 0.2,
            primary_probability: 0.2,
        }),
        Some(ContextualExactGuardEvidence {
            gain: 1.0,
            guard_probability: 0.6,
            primary_probability: 0.6,
        }),
    ];
    assert_eq!(
        select_contextual_exact_guard_from_evidence(&[direct.clone(), composed.clone()], &evidence),
        Some(1)
    );
    composed.weight = direct.base_log_score() as f32 - 10.0;
    assert_eq!(
        select_contextual_exact_guard_from_evidence(&[direct, composed], &evidence),
        None
    );
}

#[test]
fn nearby_middle_homophone_remains_selectable_without_changing_the_winner() {
    let base = product_candidate("你帮我", "ni bang wo", 5593.0, 3);
    let mut alternate = product_candidate("你绑我", "ni bang wo", 4969.0, 3);
    alternate.source_role = LexiconLayerRole::RecallOnly;
    assert!(nearby_trusted_middle_homophone(&alternate, &base));
    alternate.weight = 50.0;
    assert!(!nearby_trusted_middle_homophone(&alternate, &base));
    alternate.weight = 4969.0;
    alternate.term = "妮帮我".into();
    assert!(!nearby_trusted_middle_homophone(&alternate, &base));
    alternate.term = "你棒窝".into();
    assert!(!nearby_trusted_middle_homophone(&alternate, &base));
}

#[test]
fn reported_jishi_gb_decode_ranks_with_the_trailing_ascii_and_encodes() {
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(
            &[
                ("及时", 300.0),
                ("即使", 250.0),
                ("既是", 200.0),
                ("几十", 150.0),
                ("技师", 100.0),
            ]
            .map(|(term, weight)| ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: "ji shi".to_owned(),
                weight,
            }),
        )
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let decode = |converted_prefix: &str, right_context: &str| {
        let request = DecodeRequestPayload {
            context_epoch: 2,
            deadline_ms: 45,
            max_candidates: 8,
            raw_pinyin: "jishi".to_owned(),
            left_context: String::new(),
            converted_prefix: converted_prefix.to_owned(),
            right_context: right_context.to_owned(),
            document_right_context: String::new(),
            expected_engine_generation_id: None,
        };
        let frame = Frame::new_with_minor(
            PROTOCOL_MINOR,
            MessageKind::DecodeRequest,
            request.encode().expect("encode request"),
            7,
            1,
            11,
            13,
        )
        .expect("build request");
        let response = process_decode_request(
            &frame,
            7,
            PROTOCOL_MINOR,
            &lexicon,
            None,
            &mut IncrementalDecoder::default(),
            DecodeModels::empty([0xAB; 32]),
        )
        .expect("decode request");
        DecodeResponsePayload::decode_for_minor(&response.payload, PROTOCOL_MINOR)
            .expect("the response stays a valid frame")
            .candidates
            .into_iter()
            .map(|candidate| candidate.text)
            .collect::<Vec<_>>()
    };
    let plain = decode("", "");
    assert_eq!(plain[0], "及时");
    let mixed = decode("", "GB");
    assert_eq!(mixed[0], "几十");
    assert_eq!(
        mixed.len(),
        plain.len(),
        "only the order of the rows changes"
    );
    assert_eq!(
        decode("你好", "")[0],
        "及时",
        "a Han prefix is not an ASCII neighbor"
    );
}

#[test]
fn engine_decode_returns_candidates_and_explicit_generation_unavailable() {
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&[
            ime_lexicon::SourceEntry {
                term: "你好".to_owned(),
                pinyin: "ni hao".to_owned(),
                weight: 300.0,
            },
            ime_lexicon::SourceEntry {
                term: "拟好".to_owned(),
                pinyin: "ni hao".to_owned(),
                weight: 200.0,
            },
            ime_lexicon::SourceEntry {
                term: "你".to_owned(),
                pinyin: "ni".to_owned(),
                weight: 100.0,
            },
        ])
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let generation = [0xAB; 32];
    let mut decoder = IncrementalDecoder::default();
    let request = DecodeRequestPayload {
        context_epoch: 2,
        deadline_ms: 45,
        max_candidates: 8,
        raw_pinyin: "nihao".to_owned(),
        left_context: "欢迎使用".to_owned(),
        converted_prefix: String::new(),
        right_context: String::new(),
        document_right_context: String::new(),
        expected_engine_generation_id: None,
    };
    let frame = Frame::new_with_minor(
        PROTOCOL_MINOR,
        MessageKind::DecodeRequest,
        request.encode().expect("encode request"),
        7,
        1,
        11,
        13,
    )
    .expect("build request");
    let response = process_decode_request(
        &frame,
        7,
        PROTOCOL_MINOR,
        &lexicon,
        None,
        &mut decoder,
        DecodeModels::empty(generation),
    )
    .expect("decode request");
    let payload =
        DecodeResponsePayload::decode(&response.payload).expect("decode response payload");
    assert_eq!(payload.status, DecodeStatus::Ready);
    assert_eq!(payload.engine_generation_id, generation);
    assert_eq!(payload.consumed_input_bytes, 5);
    assert_eq!(payload.candidates[0].text, "你好");
    assert!(
        payload
            .candidates
            .iter()
            .any(|candidate| candidate.text == "你" && candidate.consumed_input_bytes == 2)
    );

    let previous_minor_frame = Frame::new_with_minor(
        1,
        MessageKind::DecodeRequest,
        request.encode().expect("encode previous-minor request"),
        7,
        2,
        11,
        14,
    )
    .expect("build previous-minor request");
    let previous_minor_response = process_decode_request(
        &previous_minor_frame,
        7,
        1,
        &lexicon,
        None,
        &mut decoder,
        DecodeModels::empty(generation),
    )
    .expect("decode previous-minor request");
    let previous_minor_payload =
        DecodeResponsePayload::decode_for_minor(&previous_minor_response.payload, 1)
            .expect("decode previous-minor response");
    assert!(
        previous_minor_payload
            .candidates
            .iter()
            .all(|candidate| candidate.consumed_input_bytes == 5)
    );
    assert!(
        previous_minor_payload
            .candidates
            .iter()
            .all(|candidate| candidate.text != "你")
    );

    let decoded_previous_minor = DecodeRequestPayload {
        raw_pinyin: "nini".to_owned(),
        ..request.clone()
    };
    let frame = Frame::new_with_minor(
        1,
        MessageKind::DecodeRequest,
        decoded_previous_minor
            .encode()
            .expect("encode decoded previous-minor request"),
        7,
        3,
        11,
        15,
    )
    .expect("build decoded previous-minor request");
    let response = process_decode_request(
        &frame,
        7,
        1,
        &lexicon,
        None,
        &mut decoder,
        DecodeModels::empty(generation),
    )
    .expect("decode previous-minor single-only pool");
    let payload = DecodeResponsePayload::decode_for_minor(&response.payload, 1)
        .expect("decode previous-minor full fallback");
    assert_eq!(payload.candidates[0].text, "你你");
    assert!(
        payload
            .candidates
            .iter()
            .all(|candidate| candidate.consumed_input_bytes == 4)
    );

    let unavailable = DecodeRequestPayload {
        expected_engine_generation_id: Some([0xCD; 32]),
        ..request
    };
    let frame = Frame::new_with_minor(
        PROTOCOL_MINOR,
        MessageKind::DecodeRequest,
        unavailable.encode().expect("encode unavailable request"),
        7,
        4,
        11,
        13,
    )
    .expect("build unavailable request");
    let response = process_decode_request(
        &frame,
        7,
        PROTOCOL_MINOR,
        &lexicon,
        None,
        &mut decoder,
        DecodeModels::empty(generation),
    )
    .expect("generation unavailable response");
    let payload =
        DecodeResponsePayload::decode(&response.payload).expect("decode unavailable payload");
    assert_eq!(payload.status, DecodeStatus::GenerationUnavailable);
    assert!(payload.candidates.is_empty());
}

#[test]
fn head_boundary_shadow_uses_conditional_context_gain_instead_of_global_frequency() {
    let mut rows = Vec::new();
    for repetition in 0..48 {
        for (context, target) in [("于是", "又发现了新问题"), ("当前", "有发现了新问题")]
        {
            for (base_rank, candidate) in
                ["有发现了新问题", "又发现了新问题"].into_iter().enumerate()
            {
                rows.push(Row {
                    case_id: format!("head-{context}-{repetition}"),
                    split: "train".to_owned(),
                    domain: "unknown".to_owned(),
                    source_group: "head-boundary-fixture".to_owned(),
                    context: context.to_owned(),
                    pinyin: "you fa xian le xin wen ti".to_owned(),
                    target: target.to_owned(),
                    candidate: candidate.to_owned(),
                    stable_id: (base_rank + 1) as u64,
                    base_weight: if base_rank == 0 { 10.0 } else { 1.0 },
                    base_rank: base_rank + 1,
                    source_class: "synthetic".to_owned(),
                    input_mode: "exact".to_owned(),
                    correction_kind: "none".to_owned(),
                    correction_cost: 0,
                    correction_count: 0,
                    segment_count: 7,
                    ngram_scores: [0.0; 5],
                });
            }
        }
    }
    let (ranker, _) = train(
        &rows,
        &FtrlConfig {
            dimension: 1 << 14,
            epochs: 24,
            l1: 0.0,
            ..FtrlConfig::default()
        },
    )
    .expect("train head-boundary fixture");
    let candidates = vec![
        product_candidate("有发现了新问题", "you fa xian le xin wen ti", 10.0, 7),
        product_candidate("又发现了新问题", "you fa xian le xin wen ti", 9.8, 7),
    ];

    let ranking = rank_head_boundary_candidates(&ranker, "于是", &candidates);
    assert_eq!(ranking[0].stable_id, candidates[1].stable_id);
    let index = ExactContextIndex::from_phrases(["于是又"]);
    assert_eq!(
        select_head_boundary_promotion(&candidates, &ranking, Some(&index), "于是"),
        Some(candidates[1].stable_id)
    );
    assert_eq!(
        select_head_boundary_promotion(
            &candidates,
            &ranking,
            Some(&ExactContextIndex::from_phrases(["于是有"])),
            "于是",
        ),
        None,
        "unobserved context-to-head boundaries stay shadow-only"
    );

    let mut weak = ranking.clone();
    weak[0].gain = weak
        .iter()
        .find(|score| score.base_index == 0)
        .unwrap()
        .gain
        + HEAD_BOUNDARY_MIN_GAIN_ADVANTAGE / 2.0;
    assert_eq!(
        select_head_boundary_promotion(&candidates, &weak, Some(&index), "于是"),
        None,
        "a weak conditional margin cannot change production Top-1"
    );

    let unrelated = vec![
        candidates[0].clone(),
        product_candidate("又开始检查问题", "you fa xian le xin wen ti", 9.8, 7),
    ];
    assert_eq!(
        select_head_boundary_promotion(&unrelated, &ranking, Some(&index), "于是"),
        None,
        "head evidence cannot cross into a different sentence suffix"
    );
}

#[test]
fn correction_ftrl_reranks_only_the_corrected_generation_pool() {
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(&[
            ime_lexicon::SourceEntry {
                term: "你好".to_owned(),
                pinyin: "ni hao".to_owned(),
                weight: 300.0,
            },
            ime_lexicon::SourceEntry {
                term: "拟好".to_owned(),
                pinyin: "ni hao".to_owned(),
                weight: 200.0,
            },
        ])
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let mut rows = Vec::new();
    for case_index in 0..24 {
        for (base_rank, (candidate, weight)) in [("你好", 300.0_f32), ("拟好", 200.0_f32)]
            .into_iter()
            .enumerate()
        {
            rows.push(Row {
                case_id: format!("corrected-{case_index}"),
                split: "train".to_owned(),
                domain: "unknown".to_owned(),
                source_group: "corrected-generation-fixture".to_owned(),
                context: "测试".to_owned(),
                pinyin: "nijhao".to_owned(),
                target: "拟好".to_owned(),
                candidate: candidate.to_owned(),
                stable_id: (base_rank + 1) as u64,
                base_weight: weight,
                base_rank: base_rank + 1,
                source_class: "synthetic".to_owned(),
                input_mode: "typo".to_owned(),
                correction_kind: "extra-letter".to_owned(),
                correction_cost: 180,
                correction_count: 1,
                segment_count: 2,
                ngram_scores: [0.0; 5],
            });
        }
    }
    let (ranker, _) = train(
        &rows,
        &FtrlConfig {
            dimension: 4096,
            epochs: 30,
            l1: 0.0,
            ..FtrlConfig::default()
        },
    )
    .expect("train correction fixture");
    let generation = [0xBC; 32];
    let request = DecodeRequestPayload {
        context_epoch: 3,
        deadline_ms: 45,
        max_candidates: 8,
        raw_pinyin: "nijhao".to_owned(),
        left_context: "测试".to_owned(),
        converted_prefix: String::new(),
        right_context: String::new(),
        document_right_context: String::new(),
        expected_engine_generation_id: None,
    };
    let frame = Frame::new_with_minor(
        PROTOCOL_MINOR,
        MessageKind::DecodeRequest,
        request.encode().expect("encode request"),
        9,
        1,
        12,
        14,
    )
    .expect("build request");
    let response = process_decode_request(
        &frame,
        9,
        PROTOCOL_MINOR,
        &lexicon,
        None,
        &mut IncrementalDecoder::default(),
        DecodeModels {
            correction_ranker: Some(&ranker),
            ..DecodeModels::empty(generation)
        },
    )
    .expect("corrected decode");
    let payload = DecodeResponsePayload::decode(&response.payload).expect("decode payload");
    assert_eq!(payload.correction, DecodeCorrectionKind::MissingLetter);
    assert_eq!(payload.candidates[0].text, "你好");
    assert_eq!(
        payload.rerank_preview.as_ref().unwrap().candidates[0].text,
        "拟好"
    );

    let exact = DecodeRequestPayload {
        raw_pinyin: "nihao".to_owned(),
        ..request
    };
    let frame = Frame::new_with_minor(
        PROTOCOL_MINOR,
        MessageKind::DecodeRequest,
        exact.encode().expect("encode exact request"),
        9,
        2,
        12,
        15,
    )
    .expect("build exact request");
    let response = process_decode_request(
        &frame,
        9,
        PROTOCOL_MINOR,
        &lexicon,
        None,
        &mut IncrementalDecoder::default(),
        DecodeModels {
            correction_ranker: Some(&ranker),
            ..DecodeModels::empty(generation)
        },
    )
    .expect("exact decode");
    let payload = DecodeResponsePayload::decode(&response.payload).expect("decode exact payload");
    assert_eq!(payload.correction, DecodeCorrectionKind::None);
    assert_eq!(payload.candidates[0].text, "你好");
}

#[test]
fn repeated_letter_fast_correction_protects_the_decoder_winner() {
    let repeated = PinyinCorrection {
        kind: CorrectionKind::ExtraLetter,
        input_start: 4,
        input_end: 8,
        typed: "jiuu".to_owned(),
        corrected_syllable: "jiu".to_owned(),
        cost: CorrectionKind::ExtraLetter.cost(),
    };
    assert!(is_repeated_letter_fast_correction(&repeated));

    let adjacent = PinyinCorrection {
        typed: "jivu".to_owned(),
        ..repeated
    };
    assert!(!is_repeated_letter_fast_correction(&adjacent));
}

#[test]
fn syntax_frame_experiment_cannot_open_the_production_endpoint() {
    assert!(
        Options::parse(
            ["--syntax-frame-experiment", "fixture.json"]
                .map(str::to_owned)
                .into_iter()
        )
        .is_err()
    );
    assert!(
        Options::parse(
            [
                "--test-endpoint-scope",
                "syntax-test",
                "--syntax-frame-experiment",
                "fixture.json"
            ]
            .map(str::to_owned)
            .into_iter()
        )
        .is_ok()
    );
}

#[test]
fn repeated_key_preserves_selectable_sentences_and_original_prefix_spans() {
    let source = [
        ("我", "wo", 29_569_260.0),
        ("握", "wo", 340_839.0),
        ("我到", "wo dao", 101_485.0),
        ("到处", "dao chu", 10_000.0),
        ("导出", "dao chu", 4500.0),
        ("道出", "dao chu", 2000.0),
        ("一份", "yi fen", 8000.0),
    ]
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    });
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&source).unwrap()).unwrap();
    for (raw, first_word_bytes, prefix_bytes) in [
        ("wodaochuyifen", 2, 5),
        ("wodaochuyyifen", 2, 5),
        ("woddaochuyifen", 2, 6),
        ("wwodaochuyifen", 3, 6),
    ] {
        let resolution = IncrementalDecoder::default()
            .resolve_with_policy(&lexicon, raw, 64, 32, TolerancePolicy::joint_v1())
            .unwrap()
            .unwrap();
        let choices = baseline_product_candidates(&lexicon, raw, &resolution, 64, false).unwrap();
        assert!(
            choices.iter().take(3).any(|choice| {
                choice.candidate.term == "我导出一份" && choice.consumed_input_bytes == raw.len()
            }),
            "{raw}: {choices:?}"
        );
        assert_eq!(choices[0].candidate.term, "我到处一份", "{raw}");
        for (text, consumed) in [("我", first_word_bytes), ("我到", prefix_bytes)] {
            let choice = choices
                .iter()
                .find(|choice| choice.candidate.term == text)
                .unwrap();
            assert_eq!(choice.consumed_input_bytes, consumed, "{raw}: {text}");
        }
        assert_eq!(
            &raw[prefix_bytes..],
            if raw.contains("yy") {
                "chuyyifen"
            } else {
                "chuyifen"
            }
        );
        assert!(
            choices
                .iter()
                .skip(CANDIDATE_PAGE_SIZE)
                .all(|choice| { choice.consumed_input_bytes < raw.len() }),
            "complete sentences must remain on the bounded homepage"
        );
        if raw == "wodaochuyyifen" {
            let ranked = product_decode_candidates_with_semantic_winner(
                &lexicon,
                raw,
                &resolution,
                64,
                None,
                Some(resolution.candidates[0].stable_id),
                None,
            )
            .unwrap();
            assert!(
                ranked
                    .iter()
                    .take(3)
                    .any(|choice| choice.candidate.term == "我导出一份"),
                "{ranked:?}"
            );
            assert_eq!(resolution.correction_count, 1);
            assert_eq!(resolution.correction.as_ref().unwrap().typed, "yyi");
            for invalid in 0..3 {
                let mut mixed = resolution.clone();
                match invalid {
                    0 => mixed.correction_count = 2,
                    1 => mixed.correction.as_mut().unwrap().input_start += 1,
                    _ => mixed.correction_cost += 100,
                }
                let rejected =
                    baseline_product_candidates(&lexicon, raw, &mixed, 64, false).unwrap();
                assert!(
                    !rejected
                        .iter()
                        .any(|choice| choice.candidate.term == "我导出一份"),
                    "unverified correction must not borrow a canonical reading"
                );
            }
            let mut mixed = resolution.clone();
            let wrong_reading = mixed
                .candidates
                .iter_mut()
                .find(|candidate| candidate.term == "我导出一份")
                .unwrap();
            wrong_reading.pinyin = "wo dao chu yi fan".to_owned();
            let rejected = baseline_product_candidates(&lexicon, raw, &mixed, 64, false).unwrap();
            assert!(
                !rejected
                    .iter()
                    .any(|choice| choice.candidate.term == "我导出一份")
            );
        }
    }
}

#[test]
fn repeated_key_projection_keeps_core_winner_with_recall_only_prefix() {
    let entries = [
        ("你", "ni", 100_000.0, LexiconLayerRole::Trusted),
        ("你到", "ni dao", 5_000.0, LexiconLayerRole::Trusted),
        ("到处", "dao chu", 10_000.0, LexiconLayerRole::Trusted),
        ("出", "chu", 100_000.0, LexiconLayerRole::Trusted),
        ("一份", "yi fen", 8_000.0, LexiconLayerRole::Trusted),
        (
            "你到处",
            "ni dao chu",
            100_000.0,
            LexiconLayerRole::RecallOnly,
        ),
    ]
    .map(
        |(term, pinyin, weight, role)| ime_lexicon::LayeredSourceEntry {
            entry: ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight,
            },
            role,
        },
    );
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode_layered(&entries).unwrap()).unwrap();
    let raw = "nidaochuyyifen";
    let resolution = IncrementalDecoder::default()
        .resolve_with_policy(&lexicon, raw, 64, 32, TolerancePolicy::joint_v1())
        .unwrap()
        .unwrap();
    assert_eq!(resolution.candidates[0].term, "你到处一份");
    assert_eq!(resolution.candidates[0].terms, ["你到处", "一份"]);
    assert_eq!(
        resolution.candidates[0].lexical_coverage.covered_syllables,
        2
    );
    // The ordinary product templates would replace this weak-coverage Core path;
    // a repeated-key projection must retain the decoder's protected first choice.
    let mut canonical = resolution.clone();
    canonical.correction = None;
    canonical.correction_count = 0;
    canonical.correction_cost = 0;
    canonical.consumed_input_bytes = raw.len() - 1;
    let ordinary =
        baseline_product_candidates(&lexicon, "nidaochuyifen", &canonical, 64, false).unwrap();
    assert_ne!(ordinary[0].candidate.term, resolution.candidates[0].term);
    let choices = baseline_product_candidates(&lexicon, raw, &resolution, 64, false).unwrap();
    assert_eq!(choices[0].candidate.term, resolution.candidates[0].term);
    assert_eq!(
        choices[0].candidate.stable_id,
        resolution.candidates[0].stable_id
    );
    assert_eq!(choices[0].consumed_input_bytes, raw.len());
    assert_eq!(
        choices
            .iter()
            .filter(|choice| choice.candidate.term == "你到处一份")
            .count(),
        1
    );
    assert!(
        choices
            .iter()
            .skip(3)
            .all(|choice| choice.consumed_input_bytes < raw.len())
    );
}

#[test]
fn partial_rows_follow_the_row_that_is_first_after_promotion() {
    let entries = [
        ("过", "guo", 7_000_000.0),
        ("国", "guo", 3_000_000.0),
        ("国富", "guo fu", 8_888.0),
        ("国服", "guo fu", 9_999.0),
        ("富民", "fu min", 68_710.0),
        ("若", "ruo", 100_000.0),
        ("弱", "ruo", 10_000.0),
    ]
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    });
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
    let raw = "guofuminruo";
    let resolution = IncrementalDecoder::default()
        .resolve_with_policy(&lexicon, raw, 64, 32, TolerancePolicy::joint_v1())
        .unwrap()
        .unwrap();
    let complete = |text: &str| ProductDecodeCandidate {
        candidate: resolution
            .candidates
            .iter()
            .find(|candidate| candidate.term == text)
            .unwrap()
            .clone(),
        consumed_input_bytes: raw.len(),
    };
    let singles = lexicon.query_leading_single_characters(raw, 8).unwrap();
    let single = |text: &str| {
        let row = singles.iter().find(|row| row.candidate.term == text).unwrap();
        ProductDecodeCandidate {
            candidate: row.candidate.clone(),
            consumed_input_bytes: row.consumed_input_bytes,
        }
    };
    let mut choices = vec![
        complete("国富民若"),
        complete("过富民若"),
        single("过"),
        single("国"),
    ];
    assert!(
        product_candidates::refresh_partial_rows_for_new_first(&lexicon, raw, &mut choices, 64)
            .unwrap()
    );
    let rows = choices
        .iter()
        .map(|choice| (choice.candidate.term.as_str(), choice.consumed_input_bytes))
        .collect::<Vec<_>>();
    // 国服 is a real word but neither aligned nor strong enough for the first page.
    assert_eq!(
        rows,
        [
            ("国富民若", raw.len()),
            ("过富民若", raw.len()),
            ("国富", 5),
            ("国", 3),
            ("过", 3),
        ]
    );

    // A partial row in first place is not a sentence to derive anything from.
    let mut partial_first = vec![single("过"), single("国")];
    let before = partial_first.clone();
    assert!(
        !product_candidates::refresh_partial_rows_for_new_first(
            &lexicon,
            raw,
            &mut partial_first,
            64
        )
        .unwrap()
    );
    assert_eq!(partial_first, before);
}

#[test]
fn a_prefix_word_a_complete_row_already_gives_yields_its_row_to_the_next_word() {
    let entries = [
        ("事实", "shi shi", 510_349.0),
        ("实施", "shi shi", 501_523.0),
        ("试试", "shi shi", 425_505.0),
        ("实时", "shi shi", 372_365.0),
        // A real word below the first-page weight.
        ("适时", "shi shi", 9_000.0),
        ("指标", "zhi biao", 300_000.0),
        ("制表", "zhi biao", 20_000.0),
        ("是", "shi", 5_000_000.0),
        ("实", "shi", 800_000.0),
    ]
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    });
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
    let raw = "shishizhibiao";
    let resolution = IncrementalDecoder::default()
        .resolve_with_policy(&lexicon, raw, 64, 32, TolerancePolicy::joint_v1())
        .unwrap()
        .unwrap();
    let complete = |text: &str| ProductDecodeCandidate {
        candidate: resolution
            .candidates
            .iter()
            .find(|candidate| candidate.term == text)
            .unwrap()
            .clone(),
        consumed_input_bytes: raw.len(),
    };
    let words = lexicon
        .query_decoded_prefix_terms("实施指标", "shi shi zhi biao", 4, 8)
        .unwrap();
    let singles = lexicon.query_leading_single_characters(raw, 8).unwrap();
    let partial = |text: &str| {
        let row = words
            .iter()
            .chain(&singles)
            .find(|row| row.candidate.term == text)
            .unwrap();
        ProductDecodeCandidate {
            candidate: row.candidate.clone(),
            consumed_input_bytes: row.consumed_input_bytes,
        }
    };
    let replace = |rows: &[ProductDecodeCandidate], page_size: usize, kept: Option<&str>| {
        let mut choices = rows.to_vec();
        let replaced = product_candidates::replace_served_prefix_words(
            &lexicon,
            raw,
            &mut choices,
            page_size,
            |candidate| kept == Some(candidate.term.as_str()),
        )
        .unwrap();
        let list = choices
            .iter()
            .map(|choice| choice.candidate.term.clone())
            .collect::<Vec<_>>();
        (replaced, list)
    };
    // 事实指标 gives 事实 with the first row's tail, and so does 试试指标 for 试试: the row goes
    // to 实时, the reading's heaviest word that no complete row gives.
    let reported = [
        complete("实施指标"),
        complete("试试指标"),
        complete("事实指标"),
        partial("实施"),
        partial("事实"),
        partial("是"),
    ];
    let (replaced, list) = replace(&reported, 5, None);
    assert_eq!(replaced, 1);
    assert_eq!(list, ["实施指标", "试试指标", "事实指标", "实施", "实时", "是"]);
    assert_eq!(reported[4].consumed_input_bytes, 6);
    // The user's own word keeps its row, and so does a row behind the first page.
    assert_eq!(replace(&reported, 5, Some("事实")).0, 0);
    assert_eq!(replace(&reported, 4, None).0, 0);
    // No complete row gives 事实: without one, or with another tail (事实制表), it stays.
    for rows in [
        vec![
            complete("实施指标"),
            complete("试试指标"),
            partial("实施"),
            partial("事实"),
            partial("是"),
        ],
        vec![
            complete("实施指标"),
            complete("事实制表"),
            partial("实施"),
            partial("事实"),
            partial("是"),
        ],
    ] {
        let before = rows
            .iter()
            .map(|choice| choice.candidate.term.clone())
            .collect::<Vec<_>>();
        assert_eq!(replace(&rows, 5, None), (0, before));
    }
    // With every strong word given by a complete row, the next (适时) lacks the first-page weight
    // and the row stays.
    let full = [
        complete("实施指标"),
        complete("试试指标"),
        complete("事实指标"),
        complete("实时指标"),
        partial("实施"),
        partial("事实"),
    ];
    assert_eq!(replace(&full, 6, None).0, 0);
}

#[test]
fn admitted_prefix_uses_a_real_decode_and_preserves_original_typo_bytes() {
    let entries = [
        ("我", "wo", 100_000.0),
        ("导出", "dao chu", 30_000.0),
        ("到处", "dao chu", 20_000.0),
        ("一份", "yi fen", 10_000.0),
        // The active-tail cases must also be able to decode their already-typed prefix.
        ("一", "yi", 1_000_000.0),
    ]
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    });
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
    for (raw, bytes, leftover) in [
        ("wodaochuyifen", 8, "yifen"),
        ("wodaochuyyifen", 8, "yyifen"),
        ("wwodaochuyifen", 9, "yifen"),
        ("woddaochuyifen", 9, "yifen"),
        ("wodaochuyife", 8, "yife"),
        ("wodaochuyyife", 8, "yyife"),
        ("wwodaochuyife", 9, "yife"),
    ] {
        let resolution = IncrementalDecoder::default()
            .resolve_with_policy(&lexicon, raw, 64, 32, TolerancePolicy::joint_v1())
            .unwrap()
            .unwrap();
        let winner = resolution
            .candidates
            .iter()
            .find(|c| c.term == "我导出一份" && c.terms == ["我", "导出", "一份"])
            .unwrap()
            .clone();
        let mut choices = vec![ProductDecodeCandidate {
            candidate: winner,
            consumed_input_bytes: raw.len(),
        }];
        assert!(
            !product_candidates::insert_admitted_sentence_prefix(
                &lexicon,
                raw,
                &resolution,
                &mut choices,
                1
            )
            .unwrap()
        );
        assert!(
            product_candidates::insert_admitted_sentence_prefix(
                &lexicon,
                raw,
                &resolution,
                &mut choices,
                64
            )
            .unwrap(),
            "{raw}: {resolution:?}"
        );
        assert_eq!(choices[1].candidate.term, "我导出");
        assert_eq!(choices[1].consumed_input_bytes, bytes);
        assert_eq!(&raw[bytes..], leftover);
        let real = lexicon
            .decode("wo dao chu", 32, 32)
            .unwrap()
            .into_iter()
            .find(|r| r.text == "我导出")
            .unwrap();
        assert_eq!(choices[1].candidate.weight, real.score);
        assert_eq!(choices[1].candidate.term_pinyin, real.term_pinyin);
        let id = choices[1].candidate.stable_id;
        assert!(
            product_candidates::insert_admitted_sentence_prefix(
                &lexicon,
                raw,
                &resolution,
                &mut choices,
                64
            )
            .unwrap()
        );
        assert_eq!(choices.len(), 2);
        assert_eq!(choices[1].candidate.stable_id, id);
        if resolution.correction_count == 1 {
            let mut unverified = resolution.clone();
            unverified.correction_count = 2;
            assert!(
                !product_candidates::insert_admitted_sentence_prefix(
                    &lexicon,
                    raw,
                    &unverified,
                    &mut choices,
                    64
                )
                .unwrap()
            );
        }
    }
}

#[test]
fn composition_ftrl_uses_internal_context_without_global_homophone_bias() {
    let mut rows = Vec::new();
    for case_index in 0..32 {
        for (context, target, base) in [
            ("系统需要重启", "机器", ["极其", "机器"]),
            ("这个方法", "极其", ["机器", "极其"]),
        ] {
            for (base_index, candidate) in base.into_iter().enumerate() {
                rows.push(Row {
                    case_id: format!("{target}-{case_index}"),
                    split: "train".to_owned(),
                    domain: "unknown".to_owned(),
                    source_group: format!("composition-{target}"),
                    context: context.to_owned(),
                    pinyin: "ji qi".to_owned(),
                    target: target.to_owned(),
                    candidate: candidate.to_owned(),
                    stable_id: (base_index + 1) as u64,
                    base_weight: 1.0,
                    base_rank: base_index + 1,
                    source_class: "synthetic".to_owned(),
                    input_mode: "exact".to_owned(),
                    correction_kind: "none".to_owned(),
                    correction_cost: 0,
                    correction_count: 0,
                    segment_count: 1,
                    ngram_scores: [0.0; 5],
                });
            }
        }
    }
    let (ranker, _) = train(
        &rows,
        &FtrlConfig {
            dimension: 4096,
            epochs: 24,
            l1: 0.0,
            ..FtrlConfig::default()
        },
    )
    .expect("train composition fixture");
    let decoded = |text: &str, terms: &[&str], readings: &[&str]| {
        let pinyin = readings.join(" ");
        Candidate {
            stable_id: ime_lexicon::stable_candidate_id(text, &pinyin),
            term: text.to_owned(),
            pinyin,
            weight: 1.0,
            score_kind: ime_lexicon::CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: readings
                    .iter()
                    .map(|reading| reading.split_ascii_whitespace().count())
                    .sum(),
                total_syllables: readings
                    .iter()
                    .map(|reading| reading.split_ascii_whitespace().count())
                    .sum(),
            },
            terms: terms.iter().map(|value| (*value).to_owned()).collect(),
            term_pinyin: readings.iter().map(|value| (*value).to_owned()).collect(),
        }
    };
    let mut resolution = CandidateResolution {
        consumed_input_bytes: "xitongxuyaochongqijiqi".len(),
        candidates: vec![
            decoded(
                "系统需要重启极其",
                &["系统", "需要", "重启", "极其"],
                &["xi tong", "xu yao", "chong qi", "ji qi"],
            ),
            decoded(
                "系统需要重启机器",
                &["系统", "需要", "重启", "机器"],
                &["xi tong", "xu yao", "chong qi", "ji qi"],
            ),
        ],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    rerank_decoded_compositions(&ranker, &mut resolution);
    assert_eq!(resolution.candidates[0].term, "系统需要重启机器");

    let method_extremely = decoded(
        "这个方法极其",
        &["这个", "方法", "极其"],
        &["zhe ge", "fang fa", "ji qi"],
    );
    let method_machine = decoded(
        "这个方法机器",
        &["这个", "方法", "机器"],
        &["zhe ge", "fang fa", "ji qi"],
    );
    assert!(
        contextual_composition_score(&ranker, &method_extremely)
            > contextual_composition_score(&ranker, &method_machine)
    );
}

#[test]
fn composition_ftrl_can_promote_a_short_cross_boundary_sentence() {
    let mut rows = Vec::new();
    for repetition in 0..48 {
        for (fixture, context, pinyin, target, candidates) in [
            ("please-word", "请", "xi shuo", "细说", ["细说", "洗说"]),
            ("please-char", "请", "xi", "细", ["细", "晰"]),
            ("please-tail", "请细", "shuo", "说", ["说", "硕"]),
            ("clear-char", "清", "xi", "洗", ["晰", "洗"]),
            ("clear-tail", "清晰", "shuo", "硕", ["说", "硕"]),
        ] {
            for (base_index, candidate) in candidates.into_iter().enumerate() {
                rows.push(Row {
                    case_id: format!("{fixture}-{repetition}"),
                    split: "train".to_owned(),
                    domain: "unknown".to_owned(),
                    source_group: "composition-boundary-fixture".to_owned(),
                    context: context.to_owned(),
                    pinyin: pinyin.to_owned(),
                    target: target.to_owned(),
                    candidate: candidate.to_owned(),
                    stable_id: (base_index + 1) as u64,
                    base_weight: 1.0,
                    base_rank: base_index + 1,
                    source_class: "synthetic".to_owned(),
                    input_mode: "exact".to_owned(),
                    correction_kind: "none".to_owned(),
                    correction_cost: 0,
                    correction_count: 0,
                    segment_count: 1,
                    ngram_scores: [0.0; 5],
                });
            }
        }
    }
    let (ranker, _) = train(
        &rows,
        &FtrlConfig {
            dimension: 1 << 14,
            epochs: 32,
            l1: 0.0,
            ..FtrlConfig::default()
        },
    )
    .expect("train boundary fixture");
    let decoded = |text: &str, terms: &[&str], readings: &[&str], weight: f32| Candidate {
        stable_id: ime_lexicon::stable_candidate_id(text, "qing xi shuo"),
        term: text.to_owned(),
        pinyin: "qing xi shuo".to_owned(),
        weight,
        score_kind: ime_lexicon::CandidateScoreKind::LexiconFrequency,
        source_role: LexiconLayerRole::Trusted,
        lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
            covered_syllables: 2,
            total_syllables: 3,
        },
        terms: terms.iter().map(|value| (*value).to_owned()).collect(),
        term_pinyin: readings.iter().map(|value| (*value).to_owned()).collect(),
    };
    let mut resolution = CandidateResolution {
        consumed_input_bytes: "qingxishuo".len(),
        candidates: vec![
            decoded("清晰说", &["清晰", "说"], &["qing xi", "shuo"], 13.2),
            decoded("请细说", &["请", "细说"], &["qing", "xi shuo"], 9.54),
        ],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };

    rerank_decoded_compositions(&ranker, &mut resolution);

    assert_eq!(resolution.candidates[0].term, "请细说");
    assert_eq!(resolution.candidates[0].term_pinyin, ["qing", "xi shuo"]);
}

#[test]
fn composition_fragmentation_guard_rejects_weaker_split_syllables_only() {
    let candidate = |text: &str, pinyin: &str, covered_syllables: usize| Candidate {
        stable_id: ime_lexicon::stable_candidate_id(text, pinyin),
        term: text.to_owned(),
        pinyin: pinyin.to_owned(),
        weight: 1.0,
        score_kind: ime_lexicon::CandidateScoreKind::LexiconFrequency,
        source_role: LexiconLayerRole::Trusted,
        lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
            covered_syllables,
            total_syllables: pinyin.split_ascii_whitespace().count(),
        },
        terms: vec![text.to_owned()],
        term_pinyin: vec![pinyin.to_owned()],
    };

    let intact = candidate("不同的毛", "bu tong de mao", 3);
    let weak_fragment = candidate("不同的吗哦", "bu tong de ma o", 3);
    assert!(decoded_candidate_has_weaker_fragmented_syllable_path(
        &weak_fragment,
        &intact
    ));

    let single = candidate("先", "xian", 0);
    let lexical_split = candidate("西安", "xi an", 2);
    assert!(
        !decoded_candidate_has_weaker_fragmented_syllable_path(&lexical_split, &single),
        "a more strongly covered lexical split must remain eligible"
    );

    let clear_say = candidate("清晰说", "qing xi shuo", 2);
    let please_explain = candidate("请细说", "qing xi shuo", 2);
    assert!(
        !decoded_candidate_has_weaker_fragmented_syllable_path(&please_explain, &clear_say),
        "word-boundary alternatives on the same syllable path must still compete"
    );
}

#[test]
fn composition_fusion_protects_base_and_requires_cross_boundary_character_evidence() {
    let base = CompositionScoreComponents {
        word: -0.40,
        character: Some(-0.39),
    };
    let weak = CompositionScoreComponents {
        word: -0.14,
        character: Some(0.02),
    };
    assert!(
        calibrated_composition_delta(base, weak, true, true, false, 1.605)
            .is_some_and(|delta| delta < COMPOSITION_FTRL_MIN_FUSED_DELTA)
    );

    let phrase_base = CompositionScoreComponents {
        word: -0.55,
        character: Some(1.01),
    };
    let same_boundaries = CompositionScoreComponents {
        word: -0.16,
        character: Some(-0.74),
    };
    assert!(
        calibrated_composition_delta(phrase_base, same_boundaries, true, true, true, 1.157)
            .is_some_and(|delta| delta >= COMPOSITION_FTRL_MIN_FUSED_DELTA)
    );

    let word_only_cross_boundary = CompositionScoreComponents {
        word: 0.31,
        character: Some(-0.49),
    };
    assert_eq!(
        calibrated_composition_delta(
            phrase_base,
            word_only_cross_boundary,
            false,
            true,
            true,
            1.44,
        ),
        None
    );

    let character_supported_cross_boundary = CompositionScoreComponents {
        word: -0.05,
        character: Some(2.37),
    };
    assert!(
        calibrated_composition_delta(
            CompositionScoreComponents {
                word: -1.71,
                character: Some(-0.20),
            },
            character_supported_cross_boundary,
            false,
            true,
            true,
            0.922,
        )
        .is_some_and(|delta| delta >= COMPOSITION_FTRL_MIN_FUSED_DELTA)
    );

    let decoded = |text: &str, syllables: usize| Candidate {
        stable_id: ime_lexicon::stable_candidate_id(text, "zhe hou xuan ci jin xing"),
        term: text.to_owned(),
        pinyin: "zhe hou xuan ci jin xing".to_owned(),
        weight: 1.0,
        score_kind: ime_lexicon::CandidateScoreKind::LexiconFrequency,
        source_role: LexiconLayerRole::Trusted,
        lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
            covered_syllables: syllables,
            total_syllables: syllables,
        },
        terms: vec![text.to_owned()],
        term_pinyin: vec!["zhe hou xuan ci jin xing".to_owned()],
    };
    assert!(preserves_long_leading_anchor(
        &decoded("这候选词进行", 6),
        &decoded("这后续按此进行", 7),
    ));
    assert!(!preserves_long_leading_anchor(
        &decoded("这候选词进行", 6),
        &decoded("着候选词进行", 6),
    ));
    assert!(preserves_long_leading_anchor(
        &decoded("清晰说", 3),
        &decoded("请细说", 3),
    ));

    let mut choose = product_candidate("那就选", "na jiu xuan", 10.09, 2);
    choose.terms = ["那就", "选"].into_iter().map(str::to_owned).collect();
    choose.term_pinyin = ["na jiu", "xuan"].into_iter().map(str::to_owned).collect();
    let mut xuan = product_candidate("那就轩", "na jiu xuan", 8.95, 2);
    xuan.terms = ["那就", "轩"].into_iter().map(str::to_owned).collect();
    xuan.term_pinyin = ["na jiu", "xuan"].into_iter().map(str::to_owned).collect();
    assert!(is_same_boundary_single_character_substitution(
        &xuan, &choose
    ));

    let mut have_option = product_candidate("之前有选项", "zhi qian you xuan xiang", 22.944, 3);
    have_option.terms = ["之前", "有", "选项"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    have_option.term_pinyin = ["zhi qian", "you", "xuan xiang"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut again_option = product_candidate("之前又选项", "zhi qian you xuan xiang", 21.374, 3);
    again_option.terms = ["之前", "又", "选项"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    again_option.term_pinyin = ["zhi qian", "you", "xuan xiang"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert!(is_same_boundary_single_character_substitution(
        &again_option,
        &have_option
    ));

    let mut inference_process = product_candidate("推演过程", "tui yan guo cheng", 14.36, 4);
    inference_process.terms = ["推演", "过程"].into_iter().map(str::to_owned).collect();
    inference_process.term_pinyin = ["tui yan", "guo cheng"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut postpone_process = product_candidate("推延过程", "tui yan guo cheng", 13.16, 4);
    postpone_process.terms = ["推延", "过程"].into_iter().map(str::to_owned).collect();
    postpone_process.term_pinyin = ["tui yan", "guo cheng"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert!(is_same_boundary_leading_lexical_substitution(
        &postpone_process,
        &inference_process
    ));
}

#[test]
fn composition_rerank_does_not_apply_the_general_gate_to_weak_cross_boundary_scores() {
    let mut decoder = product_candidate("这指标", "zhe zhi biao", 13.81, 2);
    decoder.terms = ["这", "指标"].into_iter().map(str::to_owned).collect();
    decoder.term_pinyin = ["zhe", "zhi biao"].into_iter().map(str::to_owned).collect();
    let mut weak_cross_boundary = product_candidate("这只表", "zhe zhi biao", 10.48, 2);
    weak_cross_boundary.terms = ["这只", "表"].into_iter().map(str::to_owned).collect();
    weak_cross_boundary.term_pinyin = ["zhe zhi", "biao"].into_iter().map(str::to_owned).collect();
    let candidates = vec![decoder, weak_cross_boundary];

    assert_eq!(
        select_composition_rerank_candidate(&candidates, &[Some(0.0), Some(0.454_534)], 0),
        Some((0, 0.0))
    );
    assert_eq!(
        select_composition_rerank_candidate(&candidates, &[Some(0.0), Some(1.05)], 0),
        Some((1, 1.05))
    );

    let mut especially_have = product_candidate("尤其有", "you qi you", 13.82, 2);
    especially_have.terms = ["尤其", "有"].into_iter().map(str::to_owned).collect();
    especially_have.term_pinyin = ["you qi", "you"].into_iter().map(str::to_owned).collect();
    let mut have_gasoline = product_candidate("有汽油", "you qi you", 12.84, 2);
    have_gasoline.terms = ["有", "汽油"].into_iter().map(str::to_owned).collect();
    have_gasoline.term_pinyin = ["you", "qi you"].into_iter().map(str::to_owned).collect();
    assert_eq!(
        select_composition_rerank_candidate(
            &[especially_have, have_gasoline],
            &[Some(0.0), Some(0.930_544)],
            0,
        ),
        Some((0, 0.0))
    );

    let mut alternate_head = product_candidate("又汽油", "you qi you", 11.27, 2);
    alternate_head.terms = ["又", "汽油"].into_iter().map(str::to_owned).collect();
    alternate_head.term_pinyin = ["you", "qi you"].into_iter().map(str::to_owned).collect();
    let mut especially_have = product_candidate("尤其有", "you qi you", 13.82, 2);
    especially_have.terms = ["尤其", "有"].into_iter().map(str::to_owned).collect();
    especially_have.term_pinyin = ["you qi", "you"].into_iter().map(str::to_owned).collect();
    let mut have_gasoline = product_candidate("有汽油", "you qi you", 12.84, 2);
    have_gasoline.terms = ["有", "汽油"].into_iter().map(str::to_owned).collect();
    have_gasoline.term_pinyin = ["you", "qi you"].into_iter().map(str::to_owned).collect();
    assert_eq!(
        select_composition_rerank_candidate(
            &[especially_have, have_gasoline, alternate_head],
            &[Some(0.0), Some(0.930_544), Some(1.667_233)],
            0,
        ),
        Some((0, 0.0))
    );

    let mut clear_say = product_candidate("清晰说", "qing xi shuo", 13.21, 2);
    clear_say.terms = ["清晰", "说"].into_iter().map(str::to_owned).collect();
    clear_say.term_pinyin = ["qing xi", "shuo"].into_iter().map(str::to_owned).collect();
    let mut please_explain = product_candidate("请细说", "qing xi shuo", 9.54, 2);
    please_explain.terms = ["请", "细说"].into_iter().map(str::to_owned).collect();
    please_explain.term_pinyin = ["qing", "xi shuo"].into_iter().map(str::to_owned).collect();
    assert_eq!(
        select_composition_rerank_candidate(
            &[clear_say, please_explain],
            &[Some(0.0), Some(0.351_280)],
            0,
        ),
        Some((1, 0.351_280))
    );
}

#[test]
fn composition_rerank_anchors_to_full_coverage_before_partial_score_winners() {
    let mut partial = product_candidate("那九选一", "na jiu xuan yi", 16.79, 3);
    partial.lexical_coverage.total_syllables = 4;
    let mut full = product_candidate("那就悬疑", "na jiu xuan yi", 15.06, 4);
    full.lexical_coverage.total_syllables = 4;
    let mut fragmented = product_candidate("那就选一", "na jiu xuan yi", 15.46, 2);
    fragmented.lexical_coverage.total_syllables = 4;

    assert_eq!(
        composition_rerank_base_index(&[partial, fragmented, full]),
        2
    );
}

#[test]
fn composition_rerank_anchors_a_productive_terminal_particle() {
    let mut lexical_word = product_candidate("全选拔", "quan xuan ba", 10.92, 2);
    lexical_word.terms = ["全", "选拔"].into_iter().map(str::to_owned).collect();
    lexical_word.term_pinyin = ["quan", "xuan ba"].into_iter().map(str::to_owned).collect();
    let mut terminal_particle = product_candidate("全选吧", "quan xuan ba", 9.02, 2);
    terminal_particle.terms = ["全选", "吧"].into_iter().map(str::to_owned).collect();
    terminal_particle.term_pinyin = ["quan xuan", "ba"].into_iter().map(str::to_owned).collect();

    assert!(decoded_candidate_has_productive_suffix_frame(
        &terminal_particle
    ));
    assert_eq!(
        composition_rerank_base_index(&[lexical_word, terminal_particle]),
        1
    );

    let mut subject_predicate = product_candidate("我满意了", "wo man yi le", 19.38, 2);
    subject_predicate.terms = ["我", "满意", "了"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    subject_predicate.term_pinyin = ["wo", "man yi", "le"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut false_long_word = product_candidate("握满意了", "wo man yi le", 14.92, 3);
    false_long_word.terms = ["握", "满意了"].into_iter().map(str::to_owned).collect();
    false_long_word.term_pinyin = ["wo", "man yi le"].into_iter().map(str::to_owned).collect();

    assert!(decoded_candidate_has_productive_suffix_frame(
        &subject_predicate
    ));
    assert!(!decoded_candidate_has_productive_suffix_frame(
        &false_long_word
    ));
    assert!(
        decoded_candidate_folds_terminal_particle_after_head_substitution(
            &false_long_word,
            &subject_predicate,
        )
    );
    assert_eq!(
        composition_rerank_base_index(&[subject_predicate, false_long_word]),
        0
    );

    let mut intended = product_candidate("对比下", "dui bi xia", 13.08, 2);
    intended.terms = ["对比", "下"].into_iter().map(str::to_owned).collect();
    intended.term_pinyin = ["dui bi", "xia"].into_iter().map(str::to_owned).collect();
    let mut split_before_particle = product_candidate("对比洗啊", "dui bi xi a", 10.26, 2);
    split_before_particle.terms = ["对比", "洗", "啊"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    split_before_particle.term_pinyin = ["dui bi", "xi", "a"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert!(!decoded_candidate_has_productive_suffix_frame(
        &split_before_particle
    ));
    assert_eq!(
        composition_rerank_base_index(&[intended, split_before_particle]),
        0
    );
}

#[test]
fn composition_rerank_prefers_an_intact_complete_chain_over_a_split_particle() {
    let (productive, complete) = split_particle_boundary_regression_candidates();

    assert!(decoded_candidate_has_productive_suffix_frame(&productive));
    assert!(decoded_candidate_is_less_fragmented_complete_chain(
        &complete,
        &productive,
    ));
    assert_eq!(composition_rerank_base_index(&[productive, complete]), 1);

    let (productive, mut unrelated_complete) = split_particle_boundary_regression_candidates();
    unrelated_complete.term = "急须吃瓜".to_owned();
    unrelated_complete.stable_id =
        ime_lexicon::stable_candidate_id(&unrelated_complete.term, &unrelated_complete.pinyin);
    unrelated_complete.terms[0] = "急须".to_owned();
    assert!(!decoded_candidate_is_less_fragmented_complete_chain(
        &unrelated_complete,
        &productive,
    ));
    assert_eq!(
        composition_rerank_base_index(&[productive, unrelated_complete]),
        0
    );
}

#[test]
fn composition_rerank_keeps_a_strong_long_decoder_anchor() {
    let mut intended = product_candidate("全选拔出来", "quan xuan ba chu lai", 20.04, 4);
    intended.terms = ["全", "选拔", "出来"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    intended.term_pinyin = ["quan", "xuan ba", "chu lai"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut unrelated_full = product_candidate("全选扒出来", "quan xuan ba chu lai", 18.56, 5);
    unrelated_full.terms = ["全选", "扒出来"].into_iter().map(str::to_owned).collect();
    unrelated_full.term_pinyin = ["quan xuan", "ba chu lai"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut nonterminal_particle =
        product_candidate("全选吧出来", "quan xuan ba chu lai", 18.14, 4);
    nonterminal_particle.terms = ["全选", "吧", "出来"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    nonterminal_particle.term_pinyin = ["quan xuan", "ba", "chu lai"]
        .into_iter()
        .map(str::to_owned)
        .collect();

    assert_eq!(
        composition_rerank_base_index(&[intended, unrelated_full]),
        0
    );
    assert!(decoded_candidate_has_nonterminal_sentence_particle(
        &nonterminal_particle
    ));

    let mut lexical_leading_word =
        product_candidate("比赛大屏上", "bi sai da ping shang", 18.95, 5);
    lexical_leading_word.terms = ["比赛", "大屏上"].into_iter().map(str::to_owned).collect();
    lexical_leading_word.term_pinyin = ["bi sai", "da ping shang"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut replaced_leading_word =
        product_candidate("比塞大评上", "bi sai da ping shang", 17.60, 5);
    replaced_leading_word.terms = ["比塞大", "评上"].into_iter().map(str::to_owned).collect();
    replaced_leading_word.term_pinyin = ["bi sai da", "ping shang"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert!(!preserves_long_leading_anchor(
        &lexical_leading_word,
        &replaced_leading_word
    ));
}

#[test]
fn composition_rerank_does_not_anchor_to_a_longer_fragmented_syllable_path() {
    let mut intended = product_candidate("那就选", "na jiu xuan", 10.09, 2);
    intended.lexical_coverage.total_syllables = 3;
    let mut fragmented = product_candidate("那就须按", "na jiu xu an", 6.69, 4);
    fragmented.lexical_coverage.total_syllables = 4;

    assert_eq!(composition_rerank_base_index(&[intended, fragmented]), 0);
}

#[test]
fn composition_rerank_preserves_a_closed_class_grammatical_anchor() {
    let mut grammatical = product_candidate("不组装了", "bu zu zhuang le", 18.61, 2);
    grammatical.lexical_coverage.total_syllables = 4;
    grammatical.terms = ["不", "组装", "了"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    grammatical.term_pinyin = ["bu", "zu zhuang", "le"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut fully_covered = product_candidate("不足装了", "bu zu zhuang le", 16.11, 4);
    fully_covered.lexical_coverage.total_syllables = 4;
    fully_covered.terms = ["不足", "装了"].into_iter().map(str::to_owned).collect();
    fully_covered.term_pinyin = ["bu zu", "zhuang le"]
        .into_iter()
        .map(str::to_owned)
        .collect();

    assert_eq!(
        composition_rerank_base_index(&[grammatical, fully_covered]),
        0
    );
}

#[test]
fn persistent_host_survives_clients_that_disconnect_before_handshake() {
    let scope = format!(
        "m071-pre-handshake-disconnect-{}",
        random_session_nonce().expect("test nonce")
    );
    let host_options = Options::parse(
        [
            "--persistent",
            "true",
            "--test-endpoint-scope",
            scope.as_str(),
            "--io-timeout-ms",
            "100",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .expect("host options");
    let (host_finished_tx, host_finished_rx) = mpsc::channel();
    let host = thread::spawn(move || {
        let result = run_persistent(
            host_options,
            PersistentRuntime {
                ranker: None,
                lexicon: None,
                abbreviation_lexicon: None,
                correction_ranker: None,
                composition_ranker: None,
                exact_context_ranker: None,
                exact_context_index: None,
                end_boundary_index: None,
                nextword_runtime: None,
                personalization: None,
                input_config: None,
                supported_capabilities: CAPABILITY_HEALTH | CAPABILITY_SHUTDOWN,
                engine_generation: None,
                engine_generation_id: None,
            },
        )
        .map_err(|error| error.to_string());
        let _ = host_finished_tx.send(result);
    });

    for _ in 0..32 {
        drop(connect_data_with_retry(&scope));
    }
    for _ in 0..16 {
        drop(connect_control_with_retry(&scope));
    }
    assert!(
        matches!(host_finished_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "pre-handshake disconnects must not terminate the persistent host"
    );

    let healthy = connect_data_with_retry(&scope);
    let ack = handshake(&healthy, CAPABILITY_HEALTH);
    assert_eq!(ack.capabilities, CAPABILITY_HEALTH);

    let shutdown_options = Options::parse(
        [
            "--shutdown-existing",
            "true",
            "--test-endpoint-scope",
            scope.as_str(),
            "--accept-timeout-ms",
            "300",
            "--io-timeout-ms",
            "300",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .expect("shutdown options");
    shutdown_existing_via(&shutdown_options, true).expect("management shutdown");
    let host_result = host_finished_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("host did not stop after management acknowledgement");
    host_result.expect("host returned an error");
    host.join().expect("host thread panicked");
    drop(healthy);
}

/// A same-user client that withholds its identity: the server can impersonate it, but cannot
/// open the anonymous token to read a user from.
fn connect_anonymously(pipe_name: &str) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    const SECURITY_ANONYMOUS: u32 = 0;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match fs::OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_ANONYMOUS)
            .open(pipe_name)
        {
            Ok(pipe) => return pipe,
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            Err(error) => panic!("anonymous client could not connect to {pipe_name}: {error}"),
        }
    }
}

#[test]
fn persistent_host_survives_clients_that_give_no_identity() {
    let scope = format!(
        "accept-no-identity-{}",
        random_session_nonce().expect("test nonce")
    );
    let host_options = Options::parse(
        [
            "--persistent",
            "true",
            "--test-endpoint-scope",
            scope.as_str(),
            "--io-timeout-ms",
            "100",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .expect("host options");
    let (host_finished_tx, host_finished_rx) = mpsc::channel();
    let host = thread::spawn(move || {
        let result = run_persistent(
            host_options,
            PersistentRuntime {
                ranker: None,
                lexicon: None,
                abbreviation_lexicon: None,
                correction_ranker: None,
                composition_ranker: None,
                exact_context_ranker: None,
                exact_context_index: None,
                end_boundary_index: None,
                nextword_runtime: None,
                personalization: None,
                input_config: None,
                supported_capabilities: CAPABILITY_HEALTH | CAPABILITY_SHUTDOWN,
                engine_generation: None,
                engine_generation_id: None,
            },
        )
        .map_err(|error| error.to_string());
        let _ = host_finished_tx.send(result);
    });

    let data_pipe = ime_ipc_windows::EndpointIdentity::current_scoped(&scope)
        .expect("data endpoint")
        .pipe_name;
    let control_pipe = ime_ipc_windows::EndpointIdentity::current_control_scoped(&scope)
        .expect("control endpoint")
        .pipe_name;
    // Each rejected client stays connected while the next one is served, so what serves it is
    // a listener the host armed after the rejection.
    for _ in 0..4 {
        let rejected = connect_anonymously(&data_pipe);
        let healthy = connect_data_with_retry(&scope);
        let ack = handshake(&healthy, CAPABILITY_HEALTH);
        assert_eq!(ack.capabilities, CAPABILITY_HEALTH);
        drop(rejected);

        let rejected = connect_anonymously(&control_pipe);
        drop(connect_control_with_retry(&scope));
        drop(rejected);
    }
    assert!(
        matches!(host_finished_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "a client without an identity must not terminate the persistent host"
    );

    let shutdown_options = Options::parse(
        [
            "--shutdown-existing",
            "true",
            "--test-endpoint-scope",
            scope.as_str(),
            "--accept-timeout-ms",
            "300",
            "--io-timeout-ms",
            "300",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .expect("shutdown options");
    shutdown_existing_via(&shutdown_options, true).expect("management shutdown");
    let host_result = host_finished_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("host did not stop after management acknowledgement");
    host_result.expect("host returned an error");
    host.join().expect("host thread panicked");
}

#[test]
fn data_acceptance_exceeds_the_legacy_gate_and_management_stays_independent() {
    let scope = format!(
        "m071-control-capacity-{}",
        random_session_nonce().expect("test nonce")
    );
    let host_options = Options::parse(
        [
            "--persistent",
            "true",
            "--test-endpoint-scope",
            scope.as_str(),
            "--io-timeout-ms",
            "300",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .expect("host options");
    let config_path = std::env::temp_dir().join(format!("{scope}-input-config.json"));
    let input_config = Arc::new(Mutex::new(
        InputConfigStore::open(&config_path).expect("input config store"),
    ));
    let (host_finished_tx, host_finished_rx) = mpsc::channel();
    let host = thread::spawn(move || {
        let result = run_persistent(
            host_options,
            PersistentRuntime {
                ranker: None,
                lexicon: None,
                abbreviation_lexicon: None,
                correction_ranker: None,
                composition_ranker: None,
                exact_context_ranker: None,
                exact_context_index: None,
                end_boundary_index: None,
                nextword_runtime: None,
                personalization: None,
                input_config: Some(input_config),
                supported_capabilities: CAPABILITY_HEALTH | CAPABILITY_SHUTDOWN,
                engine_generation: None,
                engine_generation_id: None,
            },
        )
        .map_err(|error| error.to_string());
        let _ = host_finished_tx.send(result);
    });

    const CONNECTIONS_BEYOND_LEGACY_GATE: usize = 12;
    let mut data_clients = Vec::new();
    for _ in 0..CONNECTIONS_BEYOND_LEGACY_GATE {
        let client = connect_data_with_retry(&scope);
        let ack = handshake(&client, CAPABILITY_HEALTH);
        assert_eq!(ack.capabilities, CAPABILITY_HEALTH);
        data_clients.push(client);
    }
    assert_eq!(data_clients.len(), CONNECTIONS_BEYOND_LEGACY_GATE);

    let rejected = connect_control_with_retry(&scope);
    let rejected_ack = handshake(&rejected, CAPABILITY_HEALTH | CAPABILITY_RANK);
    let rank_on_control = Frame::new(
        MessageKind::RankRequest,
        Vec::new(),
        rejected_ack.session_nonce,
        1,
        1,
        1,
    )
    .expect("rank frame");
    rejected
        .write_frame(&rank_on_control, Duration::from_millis(300))
        .expect("write rejected management frame");
    assert!(
        rejected.read_frame(Duration::from_millis(300)).is_err(),
        "control endpoint must close instead of accepting RankRequest"
    );
    drop(rejected);

    let config_update = connect_control_with_retry(&scope);
    let config_ack = handshake(&config_update, CAPABILITY_HEALTH | CAPABILITY_INPUT_CONFIG);
    assert_eq!(
        config_ack.capabilities,
        CAPABILITY_HEALTH | CAPABILITY_INPUT_CONFIG
    );
    let update = Frame::new(
        MessageKind::InputConfigUpdate,
        InputConfigCommand {
            field: ime_ipc_protocol::InputConfigField::FullWidthPunctuation,
            enabled: false,
        }
        .encode()
        .to_vec(),
        config_ack.session_nonce,
        1,
        0,
        0,
    )
    .expect("input config update frame");
    config_update
        .write_frame(&update, Duration::from_millis(300))
        .expect("write input config update");
    let updated_frame = config_update
        .read_frame(Duration::from_millis(300))
        .expect("read updated input config snapshot");
    assert_eq!(updated_frame.header.kind, MessageKind::InputConfigSnapshot);
    let updated = InputConfigSnapshot::decode(&updated_frame.payload).expect("updated snapshot");
    assert_eq!(updated.revision, 2);
    assert!(!updated.full_width_punctuation());
    drop(config_update);

    let script_update = connect_control_with_retry(&scope);
    let script_ack = handshake(&script_update, CAPABILITY_HEALTH | CAPABILITY_INPUT_CONFIG);
    let frame = Frame::new(
        MessageKind::InputConfigUpdate,
        InputConfigCommand {
            field: ime_ipc_protocol::InputConfigField::Traditional,
            enabled: true,
        }
        .encode()
        .to_vec(),
        script_ack.session_nonce,
        1,
        0,
        0,
    )
    .unwrap();
    script_update
        .write_frame(&frame, Duration::from_millis(300))
        .unwrap();
    let frame = script_update
        .read_frame(Duration::from_millis(300))
        .unwrap();
    let updated = InputConfigSnapshot::decode(&frame.payload).unwrap();
    assert!(updated.traditional());
    assert!(!updated.full_width_punctuation());
    assert_eq!(updated.revision, 3);
    drop(script_update);

    let config_get = connect_control_with_retry(&scope);
    let get_ack = handshake(&config_get, CAPABILITY_HEALTH | CAPABILITY_INPUT_CONFIG);
    let get = Frame::new(
        MessageKind::InputConfigGet,
        Vec::new(),
        get_ack.session_nonce,
        1,
        0,
        0,
    )
    .expect("input config get frame");
    config_get
        .write_frame(&get, Duration::from_millis(300))
        .expect("write input config get");
    let fetched_frame = config_get
        .read_frame(Duration::from_millis(300))
        .expect("read fetched input config snapshot");
    let fetched = InputConfigSnapshot::decode(&fetched_frame.payload).expect("fetched snapshot");
    assert_eq!(fetched, updated);
    drop(config_get);

    let shutdown_options = Options::parse(
        [
            "--shutdown-existing",
            "true",
            "--test-endpoint-scope",
            scope.as_str(),
            "--accept-timeout-ms",
            "300",
            "--io-timeout-ms",
            "300",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .expect("shutdown options");
    let started = Instant::now();
    shutdown_existing_via(&shutdown_options, true).expect("management shutdown");
    assert!(
        started.elapsed() <= Duration::from_millis(500),
        "management shutdown exceeded 500 ms: {:?}",
        started.elapsed()
    );

    let host_result = host_finished_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("host did not stop after management acknowledgement");
    host_result.expect("host returned an error");
    host.join().expect("host thread panicked");
    drop(data_clients);
    fs::remove_file(config_path).expect("remove test input config");
}

#[test]
fn a_second_reading_of_a_listed_text_is_dropped_before_the_response_is_encoded() {
    // baokuoyede after a long context: the completion 包括也得 (bao kuo ye dei) joined the typed
    // 包括也得 (bao kuo ye de); the repeated text made the response invalid and closed the pipe.
    let row =
        |term: &str, pinyin: &str, consumed: usize| product_candidates::ProductDecodeCandidate {
            candidate: Candidate {
                stable_id: ime_lexicon::stable_candidate_id(term, pinyin),
                term: term.into(),
                pinyin: pinyin.into(),
                weight: 1.0,
                score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: 0,
                    total_syllables: pinyin.split_ascii_whitespace().count(),
                },
                terms: vec![term.into()],
                term_pinyin: vec![pinyin.into()],
            },
            consumed_input_bytes: consumed,
        };
    let mut candidates = vec![
        row("包括也得", "bao kuo ye dei", 10),
        row("包括也的", "bao kuo ye de", 10),
        row("包括也得", "bao kuo ye de", 10),
        row("包括", "bao kuo", 6),
    ];
    assert_eq!(
        product_candidates::keep_first_of_each_text(&mut candidates),
        1
    );
    assert_eq!(
        candidates
            .iter()
            .map(|c| (c.candidate.term.as_str(), c.candidate.pinyin.as_str()))
            .collect::<Vec<_>>(),
        [
            ("包括也得", "bao kuo ye dei"),
            ("包括也的", "bao kuo ye de"),
            ("包括", "bao kuo")
        ]
    );
    let response = |rows: &[product_candidates::ProductDecodeCandidate]| DecodeResponsePayload {
        rerank_preview: None,
        context_rank_ticket: 0,
        status: DecodeStatus::Ready,
        resolution: DecodeResolutionKind::Completion,
        correction: DecodeCorrectionKind::None,
        correction_start: 0,
        correction_end: 0,
        corrected_syllable: String::new(),
        context_epoch: 1,
        elapsed_us: 1,
        engine_generation_id: [7; 32],
        lexicon_schema: LEXICON_SCHEMA_VERSION,
        decoder_schema: DECODER_SCHEMA_VERSION,
        consumed_input_bytes: 10,
        candidates: rows
            .iter()
            .enumerate()
            .map(|(index, c)| ime_ipc_protocol::DecodeCandidatePayload {
                stable_id: c.candidate.stable_id,
                text: c.candidate.term.clone(),
                score: c.candidate.weight,
                base_rank: index as u8,
                consumed_input_bytes: c.consumed_input_bytes as u16,
            })
            .collect(),
    };
    let mut repeated = candidates.clone();
    repeated.push(row("包括也得", "bao kuo ye de", 10));
    assert!(response(&repeated).encode().is_err());
    assert!(response(&candidates).encode().is_ok());
    assert_eq!(
        product_candidates::keep_first_of_each_text(&mut candidates),
        0
    );

    // qingeyezai: the refreshed prefix rows listed 亲 twice, ahead of rows the comparison preview
    // points at. The preview's ranks index the response's candidates, so it must be built after
    // the repeat is gone; built before, every rank behind the removed row is off by one and the
    // response fails its own validation (the client lost its pipe).
    let listed = vec![
        row("亲哥也在", "qin ge ye zai", 10),
        row("亲", "qin", 3),
        row("亲", "qing", 4),
        row("亲哥", "qin ge", 5),
        row("青娥也在", "qing e ye zai", 10),
    ];
    let compared = vec![
        row("青娥也在", "qing e ye zai", 10),
        row("亲哥", "qin ge", 5),
    ];
    let with_preview = |rows: &[product_candidates::ProductDecodeCandidate],
                        preview: ime_ipc_protocol::RerankPreviewPayload| {
        DecodeResponsePayload {
            rerank_preview: Some(preview),
            resolution: DecodeResolutionKind::Decoded,
            ..response(rows)
        }
    };
    let early = product_candidates::rerank_comparison_payload(&listed, &compared);
    let mut kept = listed.clone();
    assert_eq!(product_candidates::keep_first_of_each_text(&mut kept), 1);
    assert_eq!(
        with_preview(&kept, early).encode(),
        Err(ime_ipc_protocol::ProtocolError::InvalidDecodeResponse(
            "rerank primary mapping"
        ))
    );
    let late = product_candidates::rerank_comparison_payload(&kept, &compared);
    assert!(with_preview(&kept, late).encode().is_ok());
}

#[test]
fn spaces_after_chinese_text_do_not_end_the_left_context() {
    assert_eq!(
        left_context_without_trailing_spaces("日报 周报 "),
        "日报 周报"
    );
    assert_eq!(
        left_context_without_trailing_spaces("日报\u{3000} "),
        "日报"
    );
    // Nothing to remove, and a space after a Latin word, a digit or punctuation stays, as does a
    // line break after the spaces.
    for context in [
        "日报 周报",
        "use Python ",
        "第 3 ",
        "好的， ",
        "日报\n",
        "日报 \n",
        " ",
        "",
    ] {
        assert_eq!(left_context_without_trailing_spaces(context), context);
    }
}

/// docs/149 rule B4: 吉伊卡哇 (a trusted entry with the placeholder weight 85) wins the decoder's own
/// scale over 记忆卡|哇 but has no homepage weight; from four syllables it keeps the first, and the
/// composition stays the next row.
#[test]
fn product_exact_tier_keeps_a_long_trusted_entry_that_wins_the_decoder() {
    let source = [
        ("吉伊卡哇", "ji yi ka wa", 85.0),
        ("记忆卡", "ji yi ka", 5_000.0),
        ("哇", "wa", 100_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&source).unwrap()).unwrap();
    let raw = "jiyikawa";
    let direct = lexicon.query(raw, 1).expect("query the long entry").remove(0);
    let direct_stable_id = direct.stable_id;
    let mut composed = product_candidate("记忆卡哇", "ji yi ka wa", 15.6, 3);
    composed.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
    composed.terms = ["记忆卡", "哇"].into_iter().map(str::to_owned).collect();
    composed.term_pinyin = ["ji yi ka", "wa"].into_iter().map(str::to_owned).collect();
    let exact = CandidateResolution {
        consumed_input_bytes: raw.len(),
        candidates: vec![direct, composed],
        kind: CandidateResolutionKind::Exact,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let selected = product_decode_candidates_with_semantic_winner(
        &lexicon,
        raw,
        &exact,
        16,
        None,
        Some(direct_stable_id),
        None,
    )
    .expect("long entry tiers");
    assert_eq!(DECODER_ENTRY_MINIMUM_SYLLABLES, 4);
    assert_eq!(selected[0].candidate.term, "吉伊卡哇");
    assert_eq!(selected[0].candidate.terms, ["吉伊卡哇"]);
    assert_eq!(selected[1].candidate.term, "记忆卡哇");
}

#[test]
fn multichar_partial_prefix_records_choice_feedback_against_same_span_rivals() {
    let directory = std::env::temp_dir().join(format!(
        "cnime-partial-choice-{}",
        random_session_nonce().expect("test nonce")
    ));
    let path = directory.join("user-data.dpapi");
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(
            &[
                ("个人想", "ge ren xiang", 300_000.0),
                ("个人", "ge ren", 2_000_000.0),
                ("各人", "ge ren", 100_000.0),
                ("个", "ge", 1_000_000.0),
                ("人", "ren", 900_000.0),
                ("想", "xiang", 800_000.0),
            ]
            .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight,
            }),
        )
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let generation = std::cell::Cell::new(100_u64);
    let decode = |personalization: &PersonalizationState, context_id: u64, raw: &str, prefix: &str| {
        generation.set(generation.get() + 1);
        let request = DecodeRequestPayload {
            context_epoch: 1,
            deadline_ms: 45,
            max_candidates: 16,
            raw_pinyin: raw.to_owned(),
            left_context: "今天".to_owned(),
            converted_prefix: prefix.to_owned(),
            right_context: String::new(),
            document_right_context: String::new(),
            expected_engine_generation_id: None,
        };
        let frame = Frame::new(
            MessageKind::DecodeRequest,
            request.encode().expect("encode request"),
            7,
            1,
            context_id,
            generation.get(),
        )
        .expect("build request");
        let response = process_decode_request(
            &frame,
            7,
            PROTOCOL_MINOR,
            &lexicon,
            None,
            &mut IncrementalDecoder::default(),
            DecodeModels {
                personalization: Some(personalization),
                ..DecodeModels::empty([0xA6; 32])
            },
        )
        .expect("decode request");
        DecodeResponsePayload::decode(&response.payload)
            .expect("decode response")
            .candidates
            .into_iter()
            .map(|c| (c.text, usize::from(c.consumed_input_bytes)))
            .collect::<Vec<_>>()
    };
    let personalization =
        PersonalizationState::open_configured(&path, true, None).expect("open personalization");
    let partial_geren_id = ime_lexicon::stable_candidate_id("各人", "ge ren");
    let rival_id = ime_lexicon::stable_candidate_id("个人", "ge ren");
    let xiang_id = ime_lexicon::stable_candidate_id("想", "xiang");
    let count = |id: u64| {
        personalization.snapshot().candidate_choice_count(
            id,
            true,
            current_learning_time_bucket(),
            false,
        )
    };

    // A part chosen in a composition the user abandons teaches nothing.
    let rows = decode(&personalization, 40, "gerenxiang", "");
    assert!(rows.iter().any(|r| r.0 == "各人" && r.1 == "geren".len()), "{rows:?}");
    assert_eq!(
        personalization.record_candidate_selection(7, 40, generation.get(), partial_geren_id),
        CandidateFeedbackOutcome::UnknownCandidate
    );
    assert_eq!(count(partial_geren_id), 0.0);

    // The part's choice is learned when the composition completes, with that commit.
    for (round, context_id) in [41, 43].into_iter().enumerate() {
        let rows = decode(&personalization, context_id, "gerenxiang", "");
        let g2 = rows.iter().position(|r| r.0 == "各人" && r.1 == "geren".len()).unwrap();
        if round == 0 {
            // Chosen against the row shown before it; afterwards its own count competes.
            let g1 = rows.iter().position(|r| r.0 == "个人" && r.1 == "geren".len()).unwrap();
            assert!(g1 < g2, "{rows:?}");
        }
        let before = count(partial_geren_id);
        assert_eq!(
            personalization.record_candidate_selection(
                7,
                context_id,
                generation.get(),
                partial_geren_id
            ),
            CandidateFeedbackOutcome::UnknownCandidate
        );
        assert_eq!(count(partial_geren_id), before, "learned before the composition completed");
        decode(&personalization, context_id, "xiang", "各人");
        assert_eq!(
            personalization.record_candidate_selection(7, context_id, generation.get(), xiang_id),
            CandidateFeedbackOutcome::Updated
        );
        assert!(count(partial_geren_id) > before);
    }
    let choice_count = count(partial_geren_id);
    assert!(choice_count >= 1.75, "expected choice_count >= 1.75, got {choice_count}");
    assert_eq!(count(rival_id), 0.0);
    let after = decode(&personalization, 42, "geren", "");
    assert_eq!(after[0].0, "各人", "{after:?}");
    drop(personalization);
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn learning_stays_in_memory_until_the_writer_saves_it() {
    let directory = std::env::temp_dir().join(format!(
        "cnime-periodic-save-{}",
        random_session_nonce().expect("test nonce")
    ));
    let path = directory.join("user-data.dpapi");
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(
            &[("个人", "ge ren", 2_000_000.0), ("各人", "ge ren", 100_000.0)].map(
                |(term, pinyin, weight)| ime_lexicon::SourceEntry {
                    term: term.to_owned(),
                    pinyin: pinyin.to_owned(),
                    weight,
                },
            ),
        )
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let personalization =
        PersonalizationState::open_configured(&path, true, None).expect("open personalization");
    let request = DecodeRequestPayload {
        context_epoch: 1,
        deadline_ms: 45,
        max_candidates: 16,
        raw_pinyin: "geren".to_owned(),
        left_context: "今天".to_owned(),
        converted_prefix: String::new(),
        right_context: String::new(),
        document_right_context: String::new(),
        expected_engine_generation_id: None,
    };
    let frame = Frame::new(
        MessageKind::DecodeRequest,
        request.encode().expect("encode request"),
        7,
        1,
        71,
        9,
    )
    .expect("build request");
    process_decode_request(
        &frame,
        7,
        PROTOCOL_MINOR,
        &lexicon,
        None,
        &mut IncrementalDecoder::default(),
        DecodeModels {
            personalization: Some(&personalization),
            ..DecodeModels::empty([0xA6; 32])
        },
    )
    .expect("decode request");
    let chosen = ime_lexicon::stable_candidate_id("各人", "ge ren");
    assert_eq!(
        personalization.record_candidate_selection(7, 71, 9, chosen),
        CandidateFeedbackOutcome::Updated
    );
    let bucket = current_learning_time_bucket();
    // Ranking already uses it; nothing is written yet.
    assert!(personalization.snapshot().candidate_choice_count(chosen, true, bucket, false) > 0.0);
    assert!(!path.exists(), "learning was written on the selection");
    // Stopping the writer saves it.
    drop(personalization);
    assert!(path.exists());
    let reopened =
        PersonalizationState::open_configured(&path, true, None).expect("reopen personalization");
    assert!(reopened.snapshot().candidate_choice_count(chosen, true, bucket, false) > 0.0);
    drop(reopened);
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn composed_chain_skips_words_that_cut_through_a_chosen_part_or_are_recall_only() {
    let directory = std::env::temp_dir().join(format!(
        "cnime-subword-aligned-{}",
        random_session_nonce().expect("test nonce")
    ));
    let path = directory.join("user-data.dpapi");
    let entry = |term: &str, pinyin: &str, weight: f32, role| ime_lexicon::LayeredSourceEntry {
        entry: ime_lexicon::SourceEntry {
            term: term.to_owned(),
            pinyin: pinyin.to_owned(),
            weight,
        },
        role,
    };
    let trusted = ime_lexicon::LexiconLayerRole::Trusted;
    let recall_only = ime_lexicon::LexiconLayerRole::RecallOnly;
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode_layered(&[
            entry("体重", "ti zhong", 500_000.0, trusted),
            entry("过重", "guo zhong", 200_000.0, trusted),
            entry("中国", "zhong guo", 2_000_000.0, trusted),
            // Cuts through both chosen parts of 体重|过重.
            entry("重过", "zhong guo", 5_000.0, trusted),
            entry("几十", "ji shi", 300_000.0, recall_only),
            entry("十个", "shi ge", 300_000.0, trusted),
            entry("体", "ti", 400_000.0, trusted),
            entry("重", "zhong", 400_000.0, trusted),
            entry("过", "guo", 400_000.0, trusted),
            entry("几", "ji", 400_000.0, trusted),
            entry("十", "shi", 400_000.0, trusted),
            entry("个", "ge", 400_000.0, trusted),
        ])
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let generation = std::cell::Cell::new(300_u64);
    let decode = |personalization: &PersonalizationState, context_id: u64, raw: &str, prefix: &str| {
        generation.set(generation.get() + 1);
        let request = DecodeRequestPayload {
            context_epoch: 1,
            deadline_ms: 45,
            max_candidates: 16,
            raw_pinyin: raw.to_owned(),
            left_context: String::new(),
            converted_prefix: prefix.to_owned(),
            right_context: String::new(),
            document_right_context: String::new(),
            expected_engine_generation_id: None,
        };
        let frame = Frame::new(
            MessageKind::DecodeRequest,
            request.encode().expect("encode request"),
            7,
            1,
            context_id,
            generation.get(),
        )
        .expect("build request");
        process_decode_request(
            &frame,
            7,
            PROTOCOL_MINOR,
            &lexicon,
            None,
            &mut IncrementalDecoder::default(),
            DecodeModels {
                personalization: Some(personalization),
                ..DecodeModels::empty([0xA6; 32])
            },
        )
        .expect("decode request");
    };
    let select = |personalization: &PersonalizationState, context_id: u64, text: &str, pinyin: &str| {
        personalization.record_candidate_selection(
            7,
            context_id,
            generation.get(),
            ime_lexicon::stable_candidate_id(text, pinyin),
        )
    };
    let personalization =
        PersonalizationState::open_configured(&path, true, None).expect("open personalization");
    decode(&personalization, 61, "tizhongguozhong", "");
    select(&personalization, 61, "体重", "ti zhong");
    decode(&personalization, 61, "guozhong", "体重");
    assert_eq!(
        select(&personalization, 61, "过重", "guo zhong"),
        CandidateFeedbackOutcome::Updated
    );
    decode(&personalization, 62, "jishige", "");
    select(&personalization, 62, "几", "ji");
    decode(&personalization, 62, "shige", "几");
    select(&personalization, 62, "十", "shi");
    decode(&personalization, 62, "ge", "几十");
    assert_eq!(
        select(&personalization, 62, "个", "ge"),
        CandidateFeedbackOutcome::Updated
    );
    let snap = personalization.snapshot();
    assert_eq!(snap.query("ti zhong guo zhong", 8, false).unwrap().len(), 1);
    assert!(snap.query("zhong guo", 8, false).unwrap().is_empty());
    assert!(snap.query("ji shi", 8, false).unwrap().is_empty());
    assert_eq!(snap.query("shi ge", 8, false).unwrap()[0].entry.text, "十个");
    drop(personalization);
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn composed_chain_records_dictionary_attested_subwords() {
    let directory = std::env::temp_dir().join(format!(
        "cnime-subword-chain-{}",
        random_session_nonce().expect("test nonce")
    ));
    let path = directory.join("user-data.dpapi");
    let lexicon = Lexicon::from_bytes(
        ime_lexicon::encode(
            &[
                ("偏个人想", "pian ge ren xiang", 10_000.0),
                ("个人想", "ge ren xiang", 50_000.0),
                ("个人", "ge ren", 2_000_000.0),
                ("偏", "pian", 600_000.0),
                ("个", "ge", 1_000_000.0),
                ("人", "ren", 900_000.0),
                ("想", "xiang", 800_000.0),
            ]
            .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight,
            }),
        )
        .expect("encode lexicon"),
    )
    .expect("open lexicon");
    let generation = std::cell::Cell::new(120_u64);
    let decode = |personalization: &PersonalizationState, context_id: u64, raw: &str, prefix: &str| {
        generation.set(generation.get() + 1);
        let request = DecodeRequestPayload {
            context_epoch: 1,
            deadline_ms: 45,
            max_candidates: 16,
            raw_pinyin: raw.to_owned(),
            left_context: String::new(),
            converted_prefix: prefix.to_owned(),
            right_context: String::new(),
            document_right_context: String::new(),
            expected_engine_generation_id: None,
        };
        let frame = Frame::new(
            MessageKind::DecodeRequest,
            request.encode().expect("encode request"),
            7,
            1,
            context_id,
            generation.get(),
        )
        .expect("build request");
        process_decode_request(
            &frame,
            7,
            PROTOCOL_MINOR,
            &lexicon,
            None,
            &mut IncrementalDecoder::default(),
            DecodeModels {
                personalization: Some(personalization),
                ..DecodeModels::empty([0xA6; 32])
            },
        )
        .expect("decode request");
    };
    let select = |personalization: &PersonalizationState, context_id: u64, text: &str, pinyin: &str| {
        personalization.record_candidate_selection(
            7,
            context_id,
            generation.get(),
            ime_lexicon::stable_candidate_id(text, pinyin),
        )
    };
    let personalization =
        PersonalizationState::open_configured(&path, true, None).expect("open personalization");
    decode(&personalization, 51, "piangerenxiang", "");
    select(&personalization, 51, "偏", "pian");
    decode(&personalization, 51, "gerenxiang", "偏");
    select(&personalization, 51, "个", "ge");
    decode(&personalization, 51, "renxiang", "偏个");
    select(&personalization, 51, "人", "ren");
    decode(&personalization, 51, "xiang", "偏个人");
    assert_eq!(
        select(&personalization, 51, "想", "xiang"),
        CandidateFeedbackOutcome::Updated
    );
    let snap = personalization.snapshot();
    assert_eq!(snap.query("pian ge ren xiang", 8, false).unwrap().len(), 1);
    let sub_geren = snap.query("ge ren", 8, false).unwrap();
    assert_eq!(sub_geren.len(), 1, "{sub_geren:?}");
    assert_eq!(sub_geren[0].entry.text, "个人");
    let sub_gerenxiang = snap.query("ge ren xiang", 8, false).unwrap();
    assert_eq!(sub_gerenxiang.len(), 1, "{sub_gerenxiang:?}");
    assert_eq!(sub_gerenxiang[0].entry.text, "个人想");
    // Non-attested cross-part spans like "偏个人" must not be learned.
    assert!(snap.query("pian ge ren", 8, false).unwrap().is_empty());
    drop(personalization);
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn decode_request_resolves_mixed_quanpin_jianpin_and_multiword_jianpin() {
    let lex_entries = [
        ("我们", "wo men", 2000.0),
        ("我", "wo", 500.0),
        ("们", "men", 300.0),
        ("中国", "zhong guo", 2000.0),
        ("中国人", "zhong guo ren", 1800.0),
        ("中", "zhong", 600.0),
        ("国", "guo", 400.0),
        ("人", "ren", 900.0),
        ("手机", "shou ji", 1500.0),
        ("收", "shou", 400.0),
        ("就", "jiu", 1200.0),
        ("知道", "zhi dao", 1800.0),
        ("终于", "zhong yu", 1200.0),
        ("长", "zhang", 900.0),
        ("你好", "ni hao", 1900.0),
        ("世界", "shi jie", 1700.0),
    ]
    .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    });
    let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&lex_entries).unwrap()).unwrap();
    let mut abbr_entries = lexicon.abbreviation_entries(4, 16, 0.0).unwrap();
    abbr_entries.push(ime_lexicon::SourceEntry {
        term: "你".into(),
        pinyin: "ni".into(),
        weight: 100.0,
    });
    let abbr = Lexicon::from_bytes(ime_lexicon::encode(&abbr_entries).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();
    for (idx, (raw, expected)) in [
        ("shoujjzd", "手机就知道"),
        ("zhongyz", "终于长"),
        ("wmen", "我们"),
        ("zgren", "中国人"),
        ("nihaosj", "你好世界"),
        ("nhsj", "你好世界"),
    ]
    .into_iter()
    .enumerate()
    {
        let request = DecodeRequestPayload {
            context_epoch: 1,
            deadline_ms: 45,
            max_candidates: 16,
            raw_pinyin: raw.to_owned(),
            left_context: String::new(),
            converted_prefix: String::new(),
            right_context: String::new(),
            document_right_context: String::new(),
            expected_engine_generation_id: None,
        };
        let frame = Frame::new(
            MessageKind::DecodeRequest,
            request.encode().unwrap(),
            7,
            (idx + 1) as u64,
            1,
            (idx + 1) as u64,
        )
        .unwrap();
        let response = process_decode_request(
            &frame,
            7,
            PROTOCOL_MINOR,
            &lexicon,
            Some(&abbr),
            &mut decoder,
            DecodeModels::empty([0xA6; 32]),
        )
        .unwrap();
        let decoded = DecodeResponsePayload::decode(&response.payload).unwrap();
        assert!(
            !decoded.candidates.is_empty(),
            "no candidates for mixed jianpin {raw}"
        );
        assert_eq!(
            decoded.candidates[0].text, expected,
            "raw={raw}, got {:?}",
            decoded
                .candidates
                .iter()
                .map(|c| (&c.text, c.consumed_input_bytes))
                .collect::<Vec<_>>()
        );
        assert_eq!(usize::from(decoded.candidates[0].consumed_input_bytes), raw.len());
    }
}

fn connect_endpoint_with_retry(identity: &ime_ipc_windows::EndpointIdentity) -> PipeClient {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match PipeClient::connect_endpoint(identity, Duration::from_millis(50)) {
            Ok(client) => return client,
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            Err(error) => panic!("could not connect to {}: {error}", identity.pipe_name),
        }
    }
}

#[test]
fn app_container_endpoints_serve_any_client_but_never_shut_the_host_down() {
    let nonce = random_session_nonce().expect("test nonce");
    let scope = format!("app-containers-{nonce}");
    let host_options = Options::parse(
        [
            "--persistent",
            "true",
            "--test-endpoint-scope",
            scope.as_str(),
            "--io-timeout-ms",
            "100",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .expect("host options");
    let (host_finished_tx, host_finished_rx) = mpsc::channel();
    let host = thread::spawn(move || {
        let result = run_persistent(
            host_options,
            PersistentRuntime {
                ranker: None,
                lexicon: None,
                abbreviation_lexicon: None,
                correction_ranker: None,
                composition_ranker: None,
                exact_context_ranker: None,
                exact_context_index: None,
                end_boundary_index: None,
                nextword_runtime: None,
                personalization: None,
                input_config: None,
                supported_capabilities: CAPABILITY_HEALTH | CAPABILITY_SHUTDOWN,
                engine_generation: None,
                engine_generation_id: None,
            },
        )
        .map_err(|error| error.to_string());
        let _ = host_finished_tx.send(result);
    });
    let data = ime_ipc_windows::EndpointIdentity::current_for_app_containers(Some(&scope))
        .expect("data endpoint");
    let control =
        ime_ipc_windows::EndpointIdentity::current_control_for_app_containers(Some(&scope))
            .expect("control endpoint");
    // Outside LOCAL\, where every AppContainer can open them (docs/158).
    assert!(!data.pipe_name.contains(r"\LOCAL\"), "{}", data.pipe_name);
    assert!(
        !control.pipe_name.contains(r"\LOCAL\"),
        "{}",
        control.pipe_name
    );

    // Any client is served: the data endpoint answers like the desktop one but never offers
    // Shutdown.
    let client = connect_endpoint_with_retry(&data);
    let ack = handshake(&client, CAPABILITY_HEALTH | CAPABILITY_SHUTDOWN);
    assert_eq!(ack.capabilities, CAPABILITY_HEALTH);
    drop(client);

    // Nor does the control endpoint, and a Shutdown sent anyway is refused.
    let client = connect_endpoint_with_retry(&control);
    let ack = handshake(&client, CAPABILITY_HEALTH | CAPABILITY_SHUTDOWN);
    assert_eq!(ack.capabilities, CAPABILITY_HEALTH);
    let request = Frame::new(
        MessageKind::ShutdownRequest,
        Vec::new(),
        ack.session_nonce,
        1,
        0,
        0,
    )
    .expect("build ShutdownRequest");
    client
        .write_frame(&request, Duration::from_millis(500))
        .expect("write ShutdownRequest");
    assert!(
        client.read_frame(Duration::from_millis(500)).is_err(),
        "an AppContainer endpoint must not acknowledge Shutdown"
    );
    drop(client);
    thread::sleep(Duration::from_millis(200));
    assert!(
        matches!(host_finished_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "a Shutdown on an AppContainer endpoint must not stop the host"
    );

    // The single control instance, reused after every client, answers request after request,
    // and the desktop endpoints are unaffected.
    for _ in 0..20 {
        let client = connect_endpoint_with_retry(&control);
        assert_eq!(handshake(&client, CAPABILITY_HEALTH).capabilities, CAPABILITY_HEALTH);
    }
    let healthy = connect_data_with_retry(&scope);
    assert_eq!(handshake(&healthy, CAPABILITY_HEALTH).capabilities, CAPABILITY_HEALTH);
    for _ in 0..5 {
        let client = connect_control_with_retry(&scope);
        assert_eq!(handshake(&client, CAPABILITY_HEALTH).capabilities, CAPABILITY_HEALTH);
    }
    drop(healthy);

    // The desktop control endpoint still stops the host, AppContainer listeners included.
    let shutdown_options = Options::parse(
        [
            "--shutdown-existing",
            "true",
            "--test-endpoint-scope",
            scope.as_str(),
            "--accept-timeout-ms",
            "300",
            "--io-timeout-ms",
            "300",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .expect("shutdown options");
    shutdown_existing_via(&shutdown_options, true).expect("management shutdown");
    let host_result = host_finished_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("host did not stop after management acknowledgement");
    host_result.expect("host returned an error");
    host.join().expect("host thread panicked");
    assert!(
        PipeClient::connect_endpoint(&data, Duration::from_millis(100)).is_err(),
        "the AppContainer data endpoint must be gone after shutdown"
    );
    assert!(
        PipeClient::connect_endpoint(&control, Duration::from_millis(100)).is_err(),
        "the AppContainer control endpoint must be gone after shutdown"
    );
}

#[test]
fn the_package_list_options_of_docs_156_are_gone() {
    for removed in ["--app-container-client", "--test-app-container-only"] {
        assert!(
            Options::parse([removed, "true"].into_iter().map(str::to_owned)).is_err(),
            "{removed} must no longer be accepted"
        );
    }
}
