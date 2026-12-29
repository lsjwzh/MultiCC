use super::*;

#[test]
fn auto_provider_selection_prefers_codex_then_local_then_cloud() {
    assert_eq!(
        select_auto_provider(true, true, true, true, true, true),
        Some(AsrProvider::Codex)
    );
    assert_eq!(
        select_auto_provider(false, true, true, true, true, true),
        Some(AsrProvider::Local)
    );
    assert_eq!(
        select_auto_provider(false, false, true, true, true, true),
        Some(AsrProvider::OpenAi)
    );
    assert_eq!(
        select_auto_provider(false, false, false, true, true, true),
        Some(AsrProvider::Volcano)
    );
    assert_eq!(
        select_auto_provider(false, false, false, false, true, true),
        Some(AsrProvider::FunAsr)
    );
    assert_eq!(
        select_auto_provider(false, false, false, false, false, true),
        Some(AsrProvider::Whisper)
    );
    assert_eq!(
        select_auto_provider(false, false, false, false, false, false),
        None
    );
}

#[test]
fn extract_multipart_audio_bytes_finds_file_part() {
    let ct = "multipart/form-data; boundary=----MultiPartTest";
    let body = concat!(
        "------MultiPartTest\r\n",
        "Content-Disposition: form-data; name=\"model\"\r\n\r\n",
        "whisper-1\r\n",
        "------MultiPartTest\r\n",
        "Content-Disposition: form-data; name=\"file\"; filename=\"clip.wav\"\r\n",
        "Content-Type: audio/wav\r\n\r\n",
        "RIFFDATA\r\n",
        "------MultiPartTest--\r\n"
    );
    assert_eq!(
        extract_multipart_audio_bytes(ct, body.as_bytes()).as_deref(),
        Some(b"RIFFDATA".as_slice())
    );
    assert_eq!(
        extract_multipart_audio_bytes("audio/wav", b"RAW").as_deref(),
        Some(b"RAW".as_slice())
    );
}

#[test]
fn join_transcript_segments_handles_cjk_and_ascii() {
    assert_eq!(join_transcript_segments("你好", "世界"), "你好世界");
    assert_eq!(join_transcript_segments("hello", "world"), "hello world");
    assert_eq!(join_transcript_segments("", "测试"), "测试");
}

#[test]
fn pcm16_wav_and_speech_detection_work() {
    let silence = vec![0u8; 3200];
    assert!(!pcm16_has_speech(&silence));
    let mut tone = Vec::with_capacity(3200);
    for _ in 0..1600 {
        tone.extend_from_slice(&1200i16.to_le_bytes());
    }
    assert!(pcm16_has_speech(&tone));
    let wav = pcm16_to_wav(16_000, &tone);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(wav.len(), 44 + tone.len());
}

#[test]
fn align_pcm16_handles_odd_byte_boundaries() {
    let mut pending = None;
    assert_eq!(align_pcm16(&mut pending, &[1, 2, 3]), vec![1, 2]);
    assert_eq!(pending, Some(3));
    assert_eq!(align_pcm16(&mut pending, &[4, 5, 6]), vec![3, 4, 5, 6]);
    assert_eq!(pending, None);
}

#[test]
fn enrich_whisper_multipart_injects_missing_fields_without_duplicating() {
    let ct = "multipart/form-data; boundary=----TestBoundary";
    let raw = concat!(
        "------TestBoundary\r\n",
        "Content-Disposition: form-data; name=\"file\"; filename=\"a.webm\"\r\n",
        "Content-Type: audio/webm\r\n\r\n",
        "FAKEAUDIO\r\n",
        "------TestBoundary--\r\n"
    );
    let enriched = enrich_whisper_multipart(
        ct,
        raw.as_bytes(),
        "whisper-large-v3-turbo",
        Some("zh"),
        Some("MultiCC"),
    );
    let text = String::from_utf8(enriched).unwrap();
    assert!(text.contains("name=\"model\"\r\n\r\nwhisper-large-v3-turbo\r\n"));
    assert!(text.contains("name=\"language\"\r\n\r\nzh\r\n"));
    assert!(text.contains("name=\"prompt\"\r\n\r\nMultiCC\r\n"));
    assert!(text.ends_with("------TestBoundary--\r\n"));

    // Does not duplicate `model` if already present.
    let again = enrich_whisper_multipart(ct, text.as_bytes(), "whisper-1", Some("en"), None);
    let again_text = String::from_utf8(again).unwrap();
    assert_eq!(again_text.matches("name=\"model\"").count(), 1);
    assert_eq!(again_text.matches("name=\"language\"").count(), 1);
}

#[test]
fn filter_short_foreign_hallucination_only_strips_short_kana_hangul_for_zh() {
    // Bogus short kana/hangul under 350ms for zh clients -> stripped.
    assert_eq!(filter_short_foreign_hallucination("いよ。", 220, "zh"), "");
    assert_eq!(filter_short_foreign_hallucination("あ。", 300, "zh-CN"), "");
    assert_eq!(
        filter_short_foreign_hallucination("아.", 200, "zh_Hans"),
        ""
    );

    // Legitimate Chinese and English short utterances -> preserved.
    assert_eq!(filter_short_foreign_hallucination("好", 200, "zh"), "好");
    assert_eq!(filter_short_foreign_hallucination("ok", 200, "zh"), "ok");
    assert_eq!(
        filter_short_foreign_hallucination("是的。", 220, "zh"),
        "是的。"
    );

    // Non-zh clients (e.g. Japanese / Korean / auto) -> preserved.
    assert_eq!(
        filter_short_foreign_hallucination("いよ。", 220, "ja"),
        "いよ。"
    );
    assert_eq!(filter_short_foreign_hallucination("아.", 200, "ko"), "아.");
    assert_eq!(
        filter_short_foreign_hallucination("いよ。", 220, "auto"),
        "いよ。"
    );

    // Longer voiced duration (>= 350ms) or longer kana phrase (> 3 chars) -> preserved.
    assert_eq!(
        filter_short_foreign_hallucination("いよ。", 350, "zh"),
        "いよ。"
    );
    assert_eq!(
        filter_short_foreign_hallucination("こんにちは", 250, "zh"),
        "こんにちは"
    );
}

#[test]
fn should_dispatch_local_partial_fast_first_then_throttled() {
    // Below minimum audio threshold -> never dispatches.
    assert!(!should_dispatch_local_partial(
        LOCAL_WS_MIN_NEW_BYTES - 2,
        0,
        false,
        Duration::from_secs(5),
    ));

    // First partial in a segment bypasses the 700ms interval throttle.
    assert!(should_dispatch_local_partial(
        LOCAL_WS_MIN_NEW_BYTES,
        0,
        false,
        Duration::from_millis(0),
    ));

    // Subsequent partials require both new bytes AND >= 700ms elapsed.
    assert!(!should_dispatch_local_partial(
        LOCAL_WS_MIN_NEW_BYTES * 2,
        LOCAL_WS_MIN_NEW_BYTES,
        true,
        Duration::from_millis(200),
    ));
    assert!(should_dispatch_local_partial(
        LOCAL_WS_MIN_NEW_BYTES * 2,
        LOCAL_WS_MIN_NEW_BYTES,
        true,
        Duration::from_millis(LOCAL_WS_PARTIAL_INTERVAL_MS),
    ));

    // Insufficient new bytes since last partial -> skipped even after 700ms.
    assert!(!should_dispatch_local_partial(
        LOCAL_WS_MIN_NEW_BYTES + 3200,
        LOCAL_WS_MIN_NEW_BYTES,
        true,
        Duration::from_secs(2),
    ));

    // After commit resets segment_emitted_partial=false and last_partial_len=0,
    // the next segment triggers its first partial immediately again.
    assert!(should_dispatch_local_partial(
        LOCAL_WS_MIN_NEW_BYTES,
        0,
        false,
        Duration::from_millis(10),
    ));
}

#[test]
fn early_audio_buffer_aligns_and_caps_retaining_latest_bytes() {
    assert_eq!(early_pcm_limit_bytes(16_000), 160_000);
    assert_eq!(early_pcm_limit_bytes(24_000), 240_000);
    assert_eq!(early_pcm_chunk_bytes(16_000), 6_400);
    assert_eq!(early_pcm_chunk_bytes(24_000), 9_600);

    let mut buf = EarlyAudioBuffer {
        buf: Vec::new(),
        pending_byte: None,
        max_bytes: 10,
    };
    buf.push(&[1, 2, 3]);
    assert_eq!(buf.buf, vec![1, 2]);
    assert_eq!(buf.pending_byte, Some(3));

    buf.push(&[4, 5, 6, 7, 8, 9, 10, 11, 12]);
    assert_eq!(buf.buf.len(), 10);
    assert_eq!(buf.buf.len() & 1, 0);
    assert_eq!(buf.buf, vec![3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    assert_eq!(buf.pending_byte, None);

    // Overflowing again keeps the latest 10 bytes on an even boundary.
    buf.push(&[13, 14, 15, 16, 17]);
    assert_eq!(buf.buf, vec![7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
    assert_eq!(buf.pending_byte, Some(17));
}

async fn make_duplex_ws_pair() -> (
    WebSocketStream<tokio::io::DuplexStream>,
    WebSocketStream<tokio::io::DuplexStream>,
) {
    let (a, b) = tokio::io::duplex(256 * 1024);
    let server_ws = WebSocketStream::from_raw_socket(a, Role::Server, None).await;
    let client_ws = WebSocketStream::from_raw_socket(b, Role::Client, None).await;
    (server_ws, client_ws)
}

async fn recv_json<S>(ws: &mut WebSocketStream<S>) -> Value
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("ws recv timeout")
        .expect("ws stream open")
        .expect("ws frame ok");
    match msg {
        Message::Text(text) => serde_json::from_str(&text).expect("valid json"),
        other => panic!("expected text json frame, got {other:?}"),
    }
}

#[tokio::test]
async fn volcano_parallel_dial_sends_ready_immediately_and_flushes_early_pcm_and_stop() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ws_url = format!("ws://{addr}/sauc");

    let upstream_task = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        // Simulate slow cloud TLS/WS handshake (120ms).
        tokio::time::sleep(Duration::from_millis(120)).await;
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();

        let mut received_frames: Vec<(u8, i32, Vec<u8>)> = Vec::new();
        while let Some(Ok(Message::Binary(raw))) = ws.next().await {
            let (kind, seq, payload) =
                multicc_core::voice_asr::response(&raw).expect("valid volcano frame");
            received_frames.push((kind, seq, payload));
            if seq < 0 {
                let resp = multicc_core::voice_asr::frame(
                    0x9,
                    0x3,
                    true,
                    Some(seq),
                    r#"{"result":{"text":"你好火山","definite":true}}"#.as_bytes(),
                )
                .unwrap();
                ws.send(Message::Binary(resp.into())).await.unwrap();
                break;
            }
        }
        received_frames
    });

    let (mut server_ws, mut client_ws) = make_duplex_ws_pair().await;
    let turn_task = tokio::spawn(async move {
        run_volcano_turn_with_config(
            &mut server_ws,
            &ws_url,
            "test-app",
            "test-token",
            DEFAULT_VOLC_RESOURCE_ID,
            "mc_test",
            "zh",
        )
        .await
    });

    let t0 = tokio::time::Instant::now();
    let ready = recv_json(&mut client_ws).await;
    assert_eq!(ready["type"], "ready");
    assert_eq!(ready["provider"], "volcano");
    assert_eq!(ready["sampleRate"], 16000);
    // `ready` must arrive immediately, well before the 120ms upstream delay.
    assert!(t0.elapsed() < Duration::from_millis(90));

    // Stream 10,000 bytes (odd split) + stop while upstream is still handshaking.
    let pcm: Vec<u8> = (0..10_000usize).map(|i| (i & 0xff) as u8).collect();
    client_ws
        .send(Message::Binary(pcm[..3333].to_vec().into()))
        .await
        .unwrap();
    client_ws
        .send(Message::Binary(pcm[3333..].to_vec().into()))
        .await
        .unwrap();
    client_ws
        .send(Message::Text(json!({"type": "stop"}).to_string().into()))
        .await
        .unwrap();

    let final_msg = recv_json(&mut client_ws).await;
    assert_eq!(final_msg["type"], "final");
    assert_eq!(final_msg["text"], "你好火山");
    let done_msg = recv_json(&mut client_ws).await;
    assert_eq!(done_msg["type"], "done");
    assert_eq!(done_msg["text"], "你好火山");

    assert!(turn_task.await.unwrap());
    let frames = upstream_task.await.unwrap();
    assert_eq!(frames.len(), 4);
    assert_eq!((frames[0].0, frames[0].1), (0x1, 1));
    assert_eq!(
        (frames[1].0, frames[1].1, frames[1].2.len()),
        (0x2, 2, 6400)
    );
    assert_eq!(
        (frames[2].0, frames[2].1, frames[2].2.len()),
        (0x2, 3, 3600)
    );
    assert_eq!((frames[3].0, frames[3].1, frames[3].2.len()), (0x2, -4, 0));
    let mut combined = Vec::new();
    combined.extend_from_slice(&frames[1].2);
    combined.extend_from_slice(&frames[2].2);
    assert_eq!(combined, pcm);
}

#[tokio::test]
async fn openai_parallel_dial_flushes_9600b_chunks_and_commit_on_early_stop() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ws_url = format!("ws://{addr}/v1/realtime?intent=transcription");

    let upstream_task = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let mut events: Vec<Value> = Vec::new();
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            let v: Value = serde_json::from_str(&text).unwrap();
            let is_commit =
                v.get("type").and_then(Value::as_str) == Some("input_audio_buffer.commit");
            events.push(v);
            if is_commit {
                ws.send(Message::Text(
                    json!({
                        "type": "conversation.item.input_audio_transcription.completed",
                        "transcript": "hello openai"
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
                break;
            }
        }
        events
    });

    let (mut server_ws, mut client_ws) = make_duplex_ws_pair().await;
    let turn_task = tokio::spawn(async move {
        run_openai_turn_with_config(
            &mut server_ws,
            &ws_url,
            "sk-test",
            DEFAULT_OPENAI_REALTIME_MODEL,
            24_000,
            "en",
        )
        .await
    });

    let ready = recv_json(&mut client_ws).await;
    assert_eq!(ready["type"], "ready");
    assert_eq!(ready["provider"], "openai");
    assert_eq!(ready["sampleRate"], 24000);

    let pcm: Vec<u8> = (0..12_000usize).map(|i| ((i * 7) & 0xff) as u8).collect();
    client_ws
        .send(Message::Binary(pcm.clone().into()))
        .await
        .unwrap();
    client_ws
        .send(Message::Text(json!({"type": "stop"}).to_string().into()))
        .await
        .unwrap();

    let final_msg = recv_json(&mut client_ws).await;
    assert_eq!(final_msg["type"], "final");
    assert_eq!(final_msg["text"], "hello openai");
    let done_msg = recv_json(&mut client_ws).await;
    assert_eq!(done_msg["type"], "done");
    assert_eq!(done_msg["text"], "hello openai");

    assert!(turn_task.await.unwrap());
    let events = upstream_task.await.unwrap();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["type"], "transcription_session.update");
    assert_eq!(events[1]["type"], "input_audio_buffer.append");
    assert_eq!(events[2]["type"], "input_audio_buffer.append");
    assert_eq!(events[3]["type"], "input_audio_buffer.commit");
    let c1 = STANDARD
        .decode(events[1]["audio"].as_str().unwrap())
        .unwrap();
    let c2 = STANDARD
        .decode(events[2]["audio"].as_str().unwrap())
        .unwrap();
    assert_eq!(c1.len(), 9600);
    assert_eq!(c2.len(), 2400);
    let mut combined = c1;
    combined.extend_from_slice(&c2);
    assert_eq!(combined, pcm);
}

#[tokio::test]
async fn funasr_parallel_dial_flushes_6400b_chunks_and_finish_on_early_stop() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ws_url = format!("ws://{addr}/funasr");

    let upstream_task = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let mut init_seen = false;
        let mut chunks: Vec<Vec<u8>> = Vec::new();
        let mut finish_seen = false;
        while let Some(Ok(msg)) = ws.next().await {
            match msg {
                Message::Text(text) => {
                    let v: Value = serde_json::from_str(&text).unwrap();
                    if v.get("is_speaking").and_then(Value::as_bool) == Some(true) {
                        init_seen = true;
                    } else if v.get("is_speaking").and_then(Value::as_bool) == Some(false) {
                        finish_seen = true;
                        ws.send(Message::Text(
                            json!({"text": "你好FunASR", "is_final": true})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                        break;
                    }
                }
                Message::Binary(b) => chunks.push(b.to_vec()),
                _ => {}
            }
        }
        (init_seen, chunks, finish_seen)
    });

    let (mut server_ws, mut client_ws) = make_duplex_ws_pair().await;
    let turn_task = tokio::spawn(async move {
        run_funasr_turn_with_config(&mut server_ws, &ws_url, "2pass", "zh").await
    });

    let ready = recv_json(&mut client_ws).await;
    assert_eq!(ready["type"], "ready");
    assert_eq!(ready["provider"], "funasr");
    assert_eq!(ready["sampleRate"], 16000);

    let pcm: Vec<u8> = (0..8_000usize).map(|i| ((i * 13) & 0xff) as u8).collect();
    client_ws
        .send(Message::Binary(pcm.clone().into()))
        .await
        .unwrap();
    client_ws
        .send(Message::Text(json!({"type": "stop"}).to_string().into()))
        .await
        .unwrap();

    let done_msg = recv_json(&mut client_ws).await;
    assert_eq!(done_msg["type"], "done");
    assert_eq!(done_msg["text"], "你好FunASR");

    assert!(turn_task.await.unwrap());
    let (init_seen, chunks, finish_seen) = upstream_task.await.unwrap();
    assert!(init_seen);
    assert!(finish_seen);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].len(), 6400);
    assert_eq!(chunks[1].len(), 1600);
    let mut combined = chunks[0].clone();
    combined.extend_from_slice(&chunks[1]);
    assert_eq!(combined, pcm);
}

#[tokio::test]
async fn parallel_dial_cancel_aborts_immediately_and_keeps_client_alive() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ws_url = format!("ws://{addr}/hang");

    // Accept TCP but never complete WebSocket upgrade.
    let _hang_server = tokio::spawn(async move {
        if let Ok((_tcp, _)) = listener.accept().await {
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });

    let (mut server_ws, mut client_ws) = make_duplex_ws_pair().await;
    let turn_task = tokio::spawn(async move {
        run_funasr_turn_with_config(&mut server_ws, &ws_url, "2pass", "zh").await
    });

    let ready = recv_json(&mut client_ws).await;
    assert_eq!(ready["type"], "ready");

    client_ws
        .send(Message::Text(json!({"type": "cancel"}).to_string().into()))
        .await
        .unwrap();

    let done = recv_json(&mut client_ws).await;
    assert_eq!(done["type"], "done");
    assert_eq!(done["cancelled"], true);
    assert!(turn_task.await.unwrap());
}

#[tokio::test]
async fn parallel_dial_invalid_url_fails_before_ready_and_unreachable_sends_error() {
    // 1. Invalid scheme fails local validation before `ready`.
    let (mut server_ws, mut client_ws) = make_duplex_ws_pair().await;
    let t1 = tokio::spawn(async move {
        run_funasr_turn_with_config(&mut server_ws, "http://127.0.0.1:10095", "2pass", "zh").await
    });
    let err1 = recv_json(&mut client_ws).await;
    assert_eq!(err1["type"], "error");
    assert_eq!(err1["code"], "asr_invalid_url");
    assert!(t1.await.unwrap());

    // 2. Valid URL to a closed port sends `ready` first, then upstream error.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = listener.local_addr().unwrap();
    drop(listener);
    let closed_url = format!("ws://{closed_addr}/closed");

    let (mut server_ws2, mut client_ws2) = make_duplex_ws_pair().await;
    let t2 = tokio::spawn(async move {
        run_funasr_turn_with_config(&mut server_ws2, &closed_url, "2pass", "zh").await
    });
    let ready = recv_json(&mut client_ws2).await;
    assert_eq!(ready["type"], "ready");
    let err2 = recv_json(&mut client_ws2).await;
    assert_eq!(err2["type"], "error");
    assert_eq!(err2["code"], "asr_upstream_unreachable");
    assert!(t2.await.unwrap());
}
