use super::*;

pub(super) async fn run_openai_turn<S>(
    app: &App,
    client_ws: &mut WebSocketStream<S>,
    lang: &str,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let Some(api_key) = config_non_empty(app, &["OPENAI_REALTIME_API_KEY"]) else {
        return send_ws_error(
            client_ws,
            "openai_realtime_not_configured",
            "OPENAI_REALTIME_API_KEY 未配置",
        )
        .await;
    };
    let ws_url = config_non_empty(app, &["OPENAI_REALTIME_URL"])
        .unwrap_or_else(|| DEFAULT_OPENAI_REALTIME_URL.to_owned());
    let model = config_non_empty(app, &["OPENAI_REALTIME_MODEL"])
        .unwrap_or_else(|| DEFAULT_OPENAI_REALTIME_MODEL.to_owned());
    let sample_rate = config_non_empty(app, &["OPENAI_REALTIME_SAMPLE_RATE"])
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|r| *r >= 8000 && *r <= 48000)
        .unwrap_or(DEFAULT_OPENAI_SAMPLE_RATE);

    run_openai_turn_with_config(client_ws, &ws_url, &api_key, &model, sample_rate, lang).await
}

pub(super) async fn run_openai_turn_with_config<S>(
    client_ws: &mut WebSocketStream<S>,
    ws_url: &str,
    api_key: &str,
    model: &str,
    sample_rate: u32,
    lang: &str,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    if let Err((code, msg)) = validate_ws_url(ws_url) {
        return send_ws_error(client_ws, code, &msg).await;
    }

    let mut transcription = json!({ "model": model });
    let lang_trimmed = lang.trim();
    if !lang_trimmed.is_empty() && !lang_trimmed.eq_ignore_ascii_case("auto") {
        transcription["language"] = json!(lang_trimmed);
    }
    let update_type = if ws_url.contains("intent=transcription") {
        "transcription_session.update"
    } else {
        "session.update"
    };
    let session_update_text = json!({
        "type": update_type,
        "session": {
            "input_audio_format": "pcm16",
            "input_audio_transcription": transcription,
            "turn_detection": { "type": "server_vad", "silence_duration_ms": 500 },
        },
    })
    .to_string();

    if client_ws
        .send(Message::Text(
            json!({"type": "ready", "provider": "openai", "sampleRate": sample_rate})
                .to_string()
                .into(),
        ))
        .await
        .is_err()
    {
        return false;
    }

    let auth_header = format!("Bearer {api_key}");
    let (mut upstream_ws, early_pcm, mut pending_byte, early_stop) =
        match dial_and_init_while_buffering(client_ws, sample_rate, async {
            let mut ws = dial_upstream_ws(
                ws_url,
                &[
                    ("Authorization", auth_header.as_str()),
                    ("OpenAI-Beta", "realtime=v1"),
                ],
            )
            .await?;
            if ws
                .send(Message::Text(session_update_text.into()))
                .await
                .is_err()
            {
                let _ = ws.close(None).await;
                return Err((
                    "asr_init_failed",
                    "OpenAI Realtime 会话初始化失败".to_owned(),
                ));
            }
            Ok(ws)
        })
        .await
        {
            EarlyDialOutcome::Ready {
                upstream_ws,
                early_pcm,
                pending_byte,
                early_stop,
            } => (*upstream_ws, early_pcm, pending_byte, early_stop),
            EarlyDialOutcome::TurnEndedKeepAlive => return true,
            EarlyDialOutcome::ClientClosed => return false,
        };

    let chunk_size = early_pcm_chunk_bytes(sample_rate);
    for chunk in early_pcm.chunks(chunk_size) {
        let b64 = multicc_core::voice_asr::base64(chunk);
        let append = json!({
            "type": "input_audio_buffer.append",
            "audio": b64,
        });
        if upstream_ws
            .send(Message::Text(append.to_string().into()))
            .await
            .is_err()
        {
            let _ = upstream_ws.close(None).await;
            return send_ws_error(client_ws, "asr_write_failed", "语音上游写入失败").await;
        }
    }

    let mut stopping = false;
    let mut stop_deadline: Option<tokio::time::Instant> = None;
    let mut aggregate = String::new();
    let mut partial = String::new();

    if early_stop {
        stopping = true;
        pending_byte = None;
        stop_deadline = Some(tokio::time::Instant::now() + CLOUD_STOP_FINAL_TIMEOUT);
        let _ = upstream_ws
            .send(Message::Text(
                json!({"type": "input_audio_buffer.commit"})
                    .to_string()
                    .into(),
            ))
            .await;
    }

    loop {
        let timeout_fut = async {
            if let Some(deadline) = stop_deadline {
                tokio::time::sleep_until(deadline).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            _ = timeout_fut => {
                let final_text = if partial.is_empty() {
                    aggregate
                } else {
                    format!("{aggregate}{partial}")
                };
                let _ = client_ws
                    .send(Message::Text(
                        json!({"type": "done", "text": final_text}).to_string().into(),
                    ))
                    .await;
                let _ = upstream_ws.close(None).await;
                return true;
            }
            client_frame = client_ws.next() => {
                match client_frame {
                    Some(Ok(Message::Binary(pcm))) => {
                        if !stopping {
                            let aligned = align_pcm16(&mut pending_byte, &pcm);
                            if !aligned.is_empty() {
                                let b64 = multicc_core::voice_asr::base64(&aligned);
                                let append = json!({
                                    "type": "input_audio_buffer.append",
                                    "audio": b64,
                                });
                                if upstream_ws
                                    .send(Message::Text(append.to_string().into()))
                                    .await
                                    .is_err()
                                {
                                    let _ = send_ws_error(client_ws, "asr_write_failed", "语音上游写入失败").await;
                                    return true;
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            match parsed.get("type").and_then(Value::as_str) {
                                Some("stop") => {
                                    if !stopping {
                                        stopping = true;
                                        pending_byte = None;
                                        stop_deadline = Some(tokio::time::Instant::now() + CLOUD_STOP_FINAL_TIMEOUT);
                                        let _ = upstream_ws
                                            .send(Message::Text(
                                                json!({"type": "input_audio_buffer.commit"})
                                                    .to_string()
                                                    .into(),
                                            ))
                                            .await;
                                    }
                                }
                                Some("cancel") => {
                                    let _ = upstream_ws.close(None).await;
                                    let _ = client_ws
                                        .send(Message::Text(
                                            json!({"type": "done", "text": "", "cancelled": true})
                                                .to_string()
                                                .into(),
                                        ))
                                        .await;
                                    return true;
                                }
                                Some("ping") => {
                                    let _ = client_ws
                                        .send(Message::Text(json!({"type": "pong"}).to_string().into()))
                                        .await;
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if client_ws.send(Message::Pong(payload)).await.is_err() {
                            let _ = upstream_ws.close(None).await;
                            return false;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        let _ = upstream_ws.close(None).await;
                        return false;
                    }
                    _ => {}
                }
            }
            upstream_frame = upstream_ws.next() => {
                match upstream_frame {
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            match parsed.get("type").and_then(Value::as_str) {
                                Some("conversation.item.input_audio_transcription.delta") => {
                                    if let Some(delta) = parsed.get("delta").and_then(Value::as_str) {
                                        if !delta.is_empty() {
                                            partial.push_str(delta);
                                            let full = format!("{aggregate}{partial}");
                                            if client_ws
                                                .send(Message::Text(
                                                    json!({"type": "partial", "text": full})
                                                        .to_string()
                                                        .into(),
                                                ))
                                                .await
                                                .is_err()
                                            {
                                                let _ = upstream_ws.close(None).await;
                                                return false;
                                            }
                                        }
                                    }
                                }
                                Some("conversation.item.input_audio_transcription.completed") => {
                                    if let Some(transcript) =
                                        parsed.get("transcript").and_then(Value::as_str)
                                    {
                                        if !transcript.is_empty() {
                                            aggregate.push_str(transcript);
                                            partial.clear();
                                            if client_ws
                                                .send(Message::Text(
                                                    json!({"type": "final", "text": aggregate})
                                                        .to_string()
                                                        .into(),
                                                ))
                                                .await
                                                .is_err()
                                            {
                                                let _ = upstream_ws.close(None).await;
                                                return false;
                                            }
                                        }
                                    }
                                    if stopping {
                                        let _ = client_ws
                                            .send(Message::Text(
                                                json!({"type": "done", "text": aggregate})
                                                    .to_string()
                                                    .into(),
                                            ))
                                            .await;
                                        let _ = upstream_ws.close(None).await;
                                        return true;
                                    }
                                }
                                Some("error") => {
                                    let msg = parsed
                                        .get("error")
                                        .and_then(|e| e.get("message"))
                                        .and_then(Value::as_str)
                                        .unwrap_or("OpenAI realtime error");
                                    let _ = send_ws_error(client_ws, "openai_realtime_error", msg).await;
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = upstream_ws.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        let final_text = if partial.is_empty() {
                            aggregate
                        } else {
                            format!("{aggregate}{partial}")
                        };
                        let _ = client_ws
                            .send(Message::Text(
                                json!({"type": "done", "text": final_text}).to_string().into(),
                            ))
                            .await;
                        return true;
                    }
                    _ => {}
                }
            }
        }
    }
}

pub(super) async fn run_volcano_turn<S>(
    app: &App,
    client_ws: &mut WebSocketStream<S>,
    lang: &str,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let Some(app_id) = config_non_empty(app, &["VOLC_ASR_APP_ID"]) else {
        return send_ws_error(
            client_ws,
            "volcano_asr_not_configured",
            "火山 VOLC_ASR_APP_ID 未配置",
        )
        .await;
    };
    let Some(access_token) = config_non_empty(app, &["VOLC_ASR_ACCESS_TOKEN"]) else {
        return send_ws_error(
            client_ws,
            "volcano_asr_not_configured",
            "火山 VOLC_ASR_ACCESS_TOKEN 未配置",
        )
        .await;
    };
    let ws_url =
        config_non_empty(app, &["VOLC_ASR_URL"]).unwrap_or_else(|| DEFAULT_VOLC_ASR_URL.to_owned());
    let resource_id = config_non_empty(app, &["VOLC_ASR_RESOURCE_ID"])
        .unwrap_or_else(|| DEFAULT_VOLC_RESOURCE_ID.to_owned());
    let connect_id = format!("mc_{}", crate::app::now_ms());

    run_volcano_turn_with_config(
        client_ws,
        &ws_url,
        &app_id,
        &access_token,
        &resource_id,
        &connect_id,
        lang,
    )
    .await
}

pub(super) async fn run_volcano_turn_with_config<S>(
    client_ws: &mut WebSocketStream<S>,
    ws_url: &str,
    app_id: &str,
    access_token: &str,
    resource_id: &str,
    connect_id: &str,
    lang: &str,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    if let Err((code, msg)) = validate_ws_url(ws_url) {
        return send_ws_error(client_ws, code, &msg).await;
    }

    let mut req_obj = json!({
        "model_name": "bigmodel",
        "enable_itn": true,
        "enable_punc": true,
        "result_type": "single",
    });
    let lang_trimmed = lang.trim();
    if !lang_trimmed.is_empty() && !lang_trimmed.eq_ignore_ascii_case("auto") {
        req_obj["language"] = json!(lang_trimmed);
    }
    let init_cfg = json!({
        "user": { "uid": "multicc" },
        "audio": { "format": "pcm", "rate": 16000, "bits": 16, "channel": 1 },
        "request": req_obj,
    });

    let mut seq: i32 = 1;
    let init_frame = match multicc_core::voice_asr::frame(
        0x1,
        0x1,
        true,
        Some(seq),
        init_cfg.to_string().as_bytes(),
    ) {
        Ok(bytes) => bytes,
        Err(_) => {
            return send_ws_error(client_ws, "asr_init_failed", "火山引擎初始化帧编码失败").await;
        }
    };
    seq += 1;

    if client_ws
        .send(Message::Text(
            json!({"type": "ready", "provider": "volcano", "sampleRate": 16000})
                .to_string()
                .into(),
        ))
        .await
        .is_err()
    {
        return false;
    }

    let (mut upstream_ws, early_pcm, mut pending_byte, early_stop) =
        match dial_and_init_while_buffering(client_ws, 16_000, async {
            let mut ws = dial_upstream_ws(
                ws_url,
                &[
                    ("X-Api-App-Key", app_id),
                    ("X-Api-Access-Key", access_token),
                    ("X-Api-Resource-Id", resource_id),
                    ("X-Api-Connect-Id", connect_id),
                ],
            )
            .await?;
            if ws.send(Message::Binary(init_frame.into())).await.is_err() {
                let _ = ws.close(None).await;
                return Err(("asr_init_failed", "火山引擎语音上游初始化失败".to_owned()));
            }
            Ok(ws)
        })
        .await
        {
            EarlyDialOutcome::Ready {
                upstream_ws,
                early_pcm,
                pending_byte,
                early_stop,
            } => (*upstream_ws, early_pcm, pending_byte, early_stop),
            EarlyDialOutcome::TurnEndedKeepAlive => return true,
            EarlyDialOutcome::ClientClosed => return false,
        };

    let chunk_size = early_pcm_chunk_bytes(16_000);
    for chunk in early_pcm.chunks(chunk_size) {
        if let Ok(encoded) = multicc_core::voice_asr::frame(0x2, 0x1, false, Some(seq), chunk) {
            seq += 1;
            if upstream_ws
                .send(Message::Binary(encoded.into()))
                .await
                .is_err()
            {
                let _ = upstream_ws.close(None).await;
                return send_ws_error(client_ws, "asr_write_failed", "语音上游写入失败").await;
            }
        }
    }

    let mut stopping = false;
    let mut stop_deadline: Option<tokio::time::Instant> = None;
    let mut aggregate = String::new();
    let mut partial = String::new();

    if early_stop {
        stopping = true;
        pending_byte = None;
        stop_deadline = Some(tokio::time::Instant::now() + CLOUD_STOP_FINAL_TIMEOUT);
        if let Ok(last_frame) = multicc_core::voice_asr::frame(0x2, 0x3, false, Some(-seq), &[]) {
            seq += 1;
            let _ = upstream_ws.send(Message::Binary(last_frame.into())).await;
        }
    }

    loop {
        let timeout_fut = async {
            if let Some(deadline) = stop_deadline {
                tokio::time::sleep_until(deadline).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            _ = timeout_fut => {
                let final_text = if partial.is_empty() {
                    aggregate
                } else {
                    format!("{aggregate}{partial}")
                };
                let _ = client_ws
                    .send(Message::Text(
                        json!({"type": "done", "text": final_text}).to_string().into(),
                    ))
                    .await;
                let _ = upstream_ws.close(None).await;
                return true;
            }
            client_frame = client_ws.next() => {
                match client_frame {
                    Some(Ok(Message::Binary(pcm))) => {
                        if !stopping {
                            let aligned = align_pcm16(&mut pending_byte, &pcm);
                            if !aligned.is_empty() {
                                if let Ok(encoded) = multicc_core::voice_asr::frame(
                                    0x2,
                                    0x1,
                                    false,
                                    Some(seq),
                                    &aligned,
                                ) {
                                    seq += 1;
                                    if upstream_ws
                                        .send(Message::Binary(encoded.into()))
                                        .await
                                        .is_err()
                                    {
                                        let _ = send_ws_error(client_ws, "asr_write_failed", "语音上游写入失败").await;
                                        return true;
                                    }
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            match parsed.get("type").and_then(Value::as_str) {
                                Some("stop") => {
                                    if !stopping {
                                        stopping = true;
                                        pending_byte = None;
                                        stop_deadline = Some(tokio::time::Instant::now() + CLOUD_STOP_FINAL_TIMEOUT);
                                        if let Ok(last_frame) = multicc_core::voice_asr::frame(
                                            0x2,
                                            0x3,
                                            false,
                                            Some(-seq),
                                            &[],
                                        ) {
                                            seq += 1;
                                            let _ = upstream_ws
                                                .send(Message::Binary(last_frame.into()))
                                                .await;
                                        }
                                    }
                                }
                                Some("cancel") => {
                                    let _ = upstream_ws.close(None).await;
                                    let _ = client_ws
                                        .send(Message::Text(
                                            json!({"type": "done", "text": "", "cancelled": true})
                                                .to_string()
                                                .into(),
                                        ))
                                        .await;
                                    return true;
                                }
                                Some("ping") => {
                                    let _ = client_ws
                                        .send(Message::Text(json!({"type": "pong"}).to_string().into()))
                                        .await;
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if client_ws.send(Message::Pong(payload)).await.is_err() {
                            let _ = upstream_ws.close(None).await;
                            return false;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        let _ = upstream_ws.close(None).await;
                        return false;
                    }
                    _ => {}
                }
            }
            upstream_frame = upstream_ws.next() => {
                match upstream_frame {
                    Some(Ok(Message::Binary(bytes))) => {
                        let Some((kind, resp_seq, payload)) =
                            multicc_core::voice_asr::response(&bytes)
                        else {
                            continue;
                        };
                        let Ok(parsed) = serde_json::from_slice::<Value>(&payload) else {
                            continue;
                        };
                        if kind == 0x0f {
                            let msg = parsed
                                .get("error")
                                .and_then(Value::as_str)
                                .or_else(|| parsed.get("message").and_then(Value::as_str))
                                .unwrap_or("volcano asr error");
                            let _ = send_ws_error(client_ws, "volcano_asr_error", msg).await;
                            continue;
                        }
                        let result = &parsed["result"];
                        let text = result.get("text").and_then(Value::as_str).unwrap_or_default();
                        let definite = result
                            .get("definite")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if !text.is_empty() {
                            if definite || resp_seq < 0 {
                                aggregate.push_str(text);
                                partial.clear();
                                if client_ws
                                    .send(Message::Text(
                                        json!({"type": "final", "text": aggregate})
                                            .to_string()
                                            .into(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    let _ = upstream_ws.close(None).await;
                                    return false;
                                }
                            } else {
                                partial = text.to_owned();
                                let full = format!("{aggregate}{partial}");
                                if client_ws
                                    .send(Message::Text(
                                        json!({"type": "partial", "text": full})
                                            .to_string()
                                            .into(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    let _ = upstream_ws.close(None).await;
                                    return false;
                                }
                            }
                        }
                        if resp_seq < 0 && stopping {
                            let final_text = if partial.is_empty() {
                                aggregate
                            } else {
                                format!("{aggregate}{partial}")
                            };
                            let _ = client_ws
                                .send(Message::Text(
                                    json!({"type": "done", "text": final_text}).to_string().into(),
                                ))
                                .await;
                            let _ = upstream_ws.close(None).await;
                            return true;
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = upstream_ws.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        let final_text = if partial.is_empty() {
                            aggregate
                        } else {
                            format!("{aggregate}{partial}")
                        };
                        let _ = client_ws
                            .send(Message::Text(
                                json!({"type": "done", "text": final_text}).to_string().into(),
                            ))
                            .await;
                        return true;
                    }
                    _ => {}
                }
            }
        }
    }
}

pub(super) async fn run_funasr_turn<S>(
    app: &App,
    client_ws: &mut WebSocketStream<S>,
    lang: &str,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let ws_url = config_non_empty(app, &["FUNASR_WS_URL", "ASR_WS_URL"])
        .unwrap_or_else(|| "ws://127.0.0.1:10095".to_owned());
    let mode = config_non_empty(app, &["FUNASR_MODE"]).unwrap_or_else(|| "2pass".to_owned());

    run_funasr_turn_with_config(client_ws, &ws_url, &mode, lang).await
}

pub(super) async fn run_funasr_turn_with_config<S>(
    client_ws: &mut WebSocketStream<S>,
    ws_url: &str,
    mode: &str,
    lang: &str,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    if let Err((code, msg)) = validate_ws_url(ws_url) {
        return send_ws_error(client_ws, code, &msg).await;
    }

    // 预构造标准 FunASR 启动控制帧
    let start_cfg_text = json!({
        "mode": mode,
        "chunk_size": [5, 10, 5],
        "wav_name": "multicc-voice",
        "is_speaking": true,
        "wav_format": "pcm",
        "audio_fs": 16000,
        "lang": lang,
    })
    .to_string();

    if client_ws
        .send(Message::Text(
            json!({"type": "ready", "provider": "funasr", "sampleRate": 16000})
                .to_string()
                .into(),
        ))
        .await
        .is_err()
    {
        return false;
    }

    let (mut upstream_ws, early_pcm, mut pending_byte, early_stop) =
        match dial_and_init_while_buffering(client_ws, 16_000, async {
            let mut ws = dial_upstream_ws(ws_url, &[]).await?;
            if ws.send(Message::Text(start_cfg_text.into())).await.is_err() {
                let _ = ws.close(None).await;
                return Err(("asr_init_failed", "语音上游初始化失败".to_owned()));
            }
            Ok(ws)
        })
        .await
        {
            EarlyDialOutcome::Ready {
                upstream_ws,
                early_pcm,
                pending_byte,
                early_stop,
            } => (*upstream_ws, early_pcm, pending_byte, early_stop),
            EarlyDialOutcome::TurnEndedKeepAlive => return true,
            EarlyDialOutcome::ClientClosed => return false,
        };

    let chunk_size = early_pcm_chunk_bytes(16_000);
    for chunk in early_pcm.chunks(chunk_size) {
        if upstream_ws
            .send(Message::Binary(chunk.to_vec().into()))
            .await
            .is_err()
        {
            let _ = upstream_ws.close(None).await;
            return send_ws_error(client_ws, "asr_write_failed", "语音上游写入失败").await;
        }
    }

    let mut stopping = false;
    let mut stop_deadline: Option<tokio::time::Instant> = None;
    let mut accumulated = String::new();

    if early_stop {
        stopping = true;
        pending_byte = None;
        stop_deadline = Some(tokio::time::Instant::now() + STOP_FINAL_TIMEOUT);
        let _ = upstream_ws
            .send(Message::Text(
                json!({"is_speaking": false}).to_string().into(),
            ))
            .await;
    }

    loop {
        let timeout_fut = async {
            if let Some(deadline) = stop_deadline {
                tokio::time::sleep_until(deadline).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            _ = timeout_fut => {
                let _ = client_ws
                    .send(Message::Text(
                        json!({"type": "done", "text": accumulated}).to_string().into(),
                    ))
                    .await;
                let _ = upstream_ws.close(None).await;
                return true;
            }
            client_frame = client_ws.next() => {
                match client_frame {
                    Some(Ok(Message::Binary(pcm))) => {
                        if !stopping {
                            let aligned = align_pcm16(&mut pending_byte, &pcm);
                            if !aligned.is_empty()
                                && upstream_ws.send(Message::Binary(aligned.into())).await.is_err()
                            {
                                let _ = send_ws_error(client_ws, "asr_write_failed", "语音上游写入失败").await;
                                return true;
                            }
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            match parsed.get("type").and_then(Value::as_str) {
                                Some("stop") => {
                                    if !stopping {
                                        stopping = true;
                                        pending_byte = None;
                                        stop_deadline = Some(tokio::time::Instant::now() + STOP_FINAL_TIMEOUT);
                                        let _ = upstream_ws
                                            .send(Message::Text(
                                                json!({"is_speaking": false}).to_string().into(),
                                            ))
                                            .await;
                                    }
                                }
                                Some("cancel") => {
                                    let _ = upstream_ws.close(None).await;
                                    let _ = client_ws
                                        .send(Message::Text(
                                            json!({"type": "done", "text": "", "cancelled": true})
                                                .to_string()
                                                .into(),
                                        ))
                                        .await;
                                    return true;
                                }
                                Some("ping") => {
                                    let _ = client_ws
                                        .send(Message::Text(json!({"type": "pong"}).to_string().into()))
                                        .await;
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if client_ws.send(Message::Pong(payload)).await.is_err() {
                            let _ = upstream_ws.close(None).await;
                            return false;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        let _ = upstream_ws.close(None).await;
                        return false;
                    }
                    _ => {}
                }
            }
            upstream_frame = upstream_ws.next() => {
                match upstream_frame {
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            let piece = parsed
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            let is_final = parsed
                                .get("is_final")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let mode = parsed
                                .get("mode")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if !piece.is_empty() {
                                if is_final || mode.contains("offline") {
                                    accumulated = piece.to_owned();
                                } else {
                                    accumulated.push_str(piece);
                                }
                            }
                            if is_final {
                                let _ = client_ws
                                    .send(Message::Text(
                                        json!({"type": "done", "text": accumulated}).to_string().into(),
                                    ))
                                    .await;
                                let _ = upstream_ws.close(None).await;
                                return true;
                            } else if !piece.is_empty() {
                                let msg_type = if mode.contains("offline") {
                                    "final"
                                } else {
                                    "partial"
                                };
                                if client_ws
                                    .send(Message::Text(
                                        json!({"type": msg_type, "text": accumulated}).to_string().into(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    let _ = upstream_ws.close(None).await;
                                    return false;
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = upstream_ws.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        if stopping {
                            let _ = client_ws
                                .send(Message::Text(
                                    json!({"type": "done", "text": accumulated}).to_string().into(),
                                ))
                                .await;
                        } else {
                            let _ = client_ws
                                .send(close_frame(1011, "voice upstream closed"))
                                .await;
                        }
                        return true;
                    }
                    Some(Err(_)) => {
                        if stopping {
                            let _ = client_ws
                                .send(Message::Text(
                                    json!({"type": "done", "text": accumulated}).to_string().into(),
                                ))
                                .await;
                        }
                        return true;
                    }
                    _ => {}
                }
            }
        }
    }
}

pub(super) const WHISPER_WS_SAMPLE_RATE: u32 = 16_000;
pub(super) const WHISPER_WS_MAX_PCM_BYTES: usize = 10 * 1024 * 1024;
pub(super) const WHISPER_WS_PARTIAL_INTERVAL_MS: u64 = 1500;
pub(super) const WHISPER_WS_MIN_NEW_BYTES: usize = 12_800; // 0.4s @ 16kHz 16-bit mono
pub(super) const WHISPER_WS_PAUSE_MS: u64 = 450;

pub(super) fn pcm16_to_wav(sample_rate: u32, pcm: &[u8]) -> Vec<u8> {
    let data_len = pcm.len() as u32;
    let byte_rate = sample_rate * 2;
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(pcm);
    wav
}

pub(super) fn pcm16_has_speech(pcm: &[u8]) -> bool {
    if pcm.len() < 2 {
        return false;
    }
    let mut sum_sq: u64 = 0;
    let mut peak: i32 = 0;
    let mut count: u64 = 0;
    for pair in pcm.as_chunks::<2>().0 {
        let sample = i16::from_le_bytes([pair[0], pair[1]]) as i32;
        let abs = sample.abs();
        if abs > peak {
            peak = abs;
        }
        sum_sq = sum_sq.saturating_add((abs as u64) * (abs as u64));
        count += 1;
    }
    if count == 0 {
        return false;
    }
    let rms = ((sum_sq / count) as f64).sqrt();
    peak >= 350 || rms >= 120.0
}

pub(super) fn build_wav_multipart(
    wav: &[u8],
    model: &str,
    language: Option<&str>,
    prompt: Option<&str>,
) -> (String, Vec<u8>) {
    let boundary = "----MultiCCVoiceWhisperBoundary7f9a";
    let mut body = Vec::with_capacity(wav.len() + 512);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"voice.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n"
        )
        .as_bytes(),
    );
    if let Some(lang) = language.map(str::trim).filter(|s| !s.is_empty()) {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\n{lang}\r\n"
            )
            .as_bytes(),
        );
    }
    if let Some(prompt_text) = prompt.map(str::trim).filter(|s| !s.is_empty()) {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\n{prompt_text}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

pub(super) async fn transcribe_pcm_whisper(
    client: reqwest::Client,
    endpoint: String,
    api_key: String,
    model: String,
    language: Option<String>,
    prompt: Option<String>,
    pcm: Vec<u8>,
) -> Result<String, String> {
    let trimmed = trim_pcm16_silence(&pcm, WHISPER_WS_SAMPLE_RATE);
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let wav = pcm16_to_wav(WHISPER_WS_SAMPLE_RATE, trimmed);
    let (content_type, body) =
        build_wav_multipart(&wav, &model, language.as_deref(), prompt.as_deref());
    let resp = client
        .post(&endpoint)
        .header("Authorization", format!("Bearer {api_key}"))
        .header("Content-Type", content_type)
        .body(body)
        .send()
        .await
        .map_err(|e| format!("语音识别上游不可达: {e}"))?;
    let status = resp.status();
    let text_body = resp
        .text()
        .await
        .map_err(|e| format!("读取语音识别结果失败: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "语音识别上游返回 HTTP {}: {}",
            status.as_u16(),
            text_body
        ));
    }
    let transcript = serde_json::from_str::<Value>(&text_body)
        .ok()
        .and_then(|val| val.get("text").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or(text_body);
    Ok(transcript.trim().to_owned())
}

/// Whisper-over-WS: buffers 16kHz PCM16, runs live partial transcription while
/// speaking + silence-pause finalization + final transcription on `stop`.
pub(super) async fn run_whisper_turn<S>(
    app: &App,
    client_ws: &mut WebSocketStream<S>,
    lang: &str,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let Some(api_key) = config_non_empty(app, &["WHISPER_API_KEY", "OPENROUTER_API_KEY"]) else {
        return send_ws_error(
            client_ws,
            "voice_not_ready",
            "语音识别未就绪（缺少 WHISPER_API_KEY）",
        )
        .await;
    };
    let base_url = config_non_empty(app, &["WHISPER_BASE_URL"])
        .unwrap_or_else(|| "https://api.openai.com/v1".to_owned());
    let endpoint = format!("{}/audio/transcriptions", base_url.trim_end_matches('/'));
    let model = config_non_empty(app, &["WHISPER_MODEL"]).unwrap_or_else(|| "whisper-1".to_owned());
    let language = config_non_empty(app, &["WHISPER_LANGUAGE"]).or_else(|| {
        let trimmed = lang.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    });
    let prompt = config_non_empty(app, &["WHISPER_PROMPT"]);

    let client = match build_whisper_http_client(app, &endpoint).await {
        Ok(c) => c,
        Err(err) => {
            return send_ws_error(
                client_ws,
                "voice_client_error",
                &format!("创建语音识别客户端失败: {err}"),
            )
            .await;
        }
    };

    if client_ws
        .send(Message::Text(
            json!({"type": "ready", "provider": "whisper", "sampleRate": WHISPER_WS_SAMPLE_RATE})
                .to_string()
                .into(),
        ))
        .await
        .is_err()
    {
        return false;
    }

    let mut pending_byte: Option<u8> = None;
    let mut pcm_buf: Vec<u8> = Vec::new();
    let mut has_speech = false;
    let mut last_transcribed_len: usize = 0;
    let mut last_text = String::new();
    let mut silent_ms: u64 = 0;
    let mut speech_since_last_pause = false;

    type WhisperTask = (usize, bool, tokio::task::JoinHandle<Result<String, String>>);
    let mut inflight: Option<WhisperTask> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_dispatch_at = tokio::time::Instant::now();

    loop {
        tokio::select! {
            result = async {
                (&mut inflight.as_mut().expect("guarded by if").2).await
            }, if inflight.is_some() => {
                let (snap_len, is_pause_final, _) = inflight.take().expect("guarded by if");
                if let Ok(Ok(text)) = result {
                    last_transcribed_len = snap_len;
                    if !text.is_empty() {
                        last_text = text.clone();
                        let kind = if is_pause_final { "final" } else { "partial" };
                        if client_ws
                            .send(Message::Text(
                                json!({"type": kind, "text": text}).to_string().into(),
                            ))
                            .await
                            .is_err()
                        {
                            return false;
                        }
                    }
                }
            }
            _ = tick.tick() => {
                // Launch periodic partial or silence-pause final transcription.
                if inflight.is_none() && has_speech && pcm_buf.len() > last_transcribed_len {
                    let new_bytes = pcm_buf.len() - last_transcribed_len;
                    let pause_ready = speech_since_last_pause && silent_ms >= WHISPER_WS_PAUSE_MS;
                    let periodic_ready = new_bytes >= WHISPER_WS_MIN_NEW_BYTES
                        && last_dispatch_at.elapsed() >= Duration::from_millis(WHISPER_WS_PARTIAL_INTERVAL_MS);
                    if pause_ready || periodic_ready {
                        if pause_ready {
                            speech_since_last_pause = false;
                        }
                        last_dispatch_at = tokio::time::Instant::now();
                        let snap = pcm_buf.clone();
                        let snap_len = snap.len();
                        let task = tokio::spawn(transcribe_pcm_whisper(
                            client.clone(),
                            endpoint.clone(),
                            api_key.clone(),
                            model.clone(),
                            language.clone(),
                            prompt.clone(),
                            snap,
                        ));
                        inflight = Some((snap_len, pause_ready, task));
                    }
                }
            }
            frame = client_ws.next() => {
                match frame {
                    Some(Ok(Message::Binary(raw))) => {
                        let aligned = align_pcm16(&mut pending_byte, &raw);
                        if !aligned.is_empty() {
                            let chunk_ms = (aligned.len() as u64) * 1000 / ((WHISPER_WS_SAMPLE_RATE as u64) * 2);
                            if pcm16_has_speech(&aligned) {
                                has_speech = true;
                                speech_since_last_pause = true;
                                silent_ms = 0;
                            } else if has_speech {
                                silent_ms = silent_ms.saturating_add(chunk_ms.max(20));
                            }
                            if pcm_buf.len().saturating_add(aligned.len()) <= WHISPER_WS_MAX_PCM_BYTES {
                                pcm_buf.extend_from_slice(&aligned);
                            }
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            match parsed.get("type").and_then(Value::as_str) {
                                Some("stop") => {
                                    // Wait briefly if an inflight request already covers all audio.
                                    if let Some((snap_len, _, handle)) = inflight.take() {
                                        if snap_len == pcm_buf.len() {
                                            if let Ok(Ok(t)) = handle.await {
                                                last_transcribed_len = snap_len;
                                                if !t.is_empty() {
                                                    last_text = t;
                                                }
                                            }
                                        } else {
                                            handle.abort();
                                        }
                                    }
                                    if has_speech && pcm_buf.len() > last_transcribed_len {
                                        match transcribe_pcm_whisper(
                                            client.clone(),
                                            endpoint.clone(),
                                            api_key.clone(),
                                            model.clone(),
                                            language.clone(),
                                            prompt.clone(),
                                            pcm_buf,
                                        )
                                        .await
                                        {
                                            Ok(t) => {
                                                if !t.is_empty() {
                                                    last_text = t;
                                                }
                                            }
                                            Err(err) if last_text.is_empty() => {
                                                return send_ws_error(
                                                    client_ws,
                                                    "whisper_upstream_error",
                                                    &err,
                                                )
                                                .await;
                                            }
                                            Err(_) => {}
                                        }
                                    }
                                    if !last_text.is_empty()
                                        && client_ws
                                            .send(Message::Text(
                                                json!({"type": "final", "text": last_text})
                                                    .to_string()
                                                    .into(),
                                            ))
                                            .await
                                            .is_err()
                                    {
                                        return false;
                                    }
                                    return client_ws
                                        .send(Message::Text(
                                            json!({"type": "done", "text": last_text})
                                                .to_string()
                                                .into(),
                                        ))
                                        .await
                                        .is_ok();
                                }
                                Some("cancel") => {
                                    if let Some((_, _, handle)) = inflight.take() {
                                        handle.abort();
                                    }
                                    return client_ws
                                        .send(Message::Text(
                                            json!({"type": "done", "text": "", "cancelled": true})
                                                .to_string()
                                                .into(),
                                        ))
                                        .await
                                        .is_ok();
                                }
                                Some("ping") => {
                                    let _ = client_ws
                                        .send(Message::Text(
                                            json!({"type": "pong"}).to_string().into(),
                                        ))
                                        .await;
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = client_ws.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        if let Some((_, _, handle)) = inflight.take() {
                            handle.abort();
                        }
                        return false;
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Codex official-account dictation turn: buffers 16kHz PCM16 and posts WAV
/// clips to the ChatGPT `/backend-api/transcribe` endpoint. Partial results
/// follow the same pause/interval heuristic as the Whisper WS fallback; an
/// unimplemented upstream surfaces as an explicit WS error on the final clip.
pub(super) async fn run_codex_turn<S>(
    app: &std::sync::Arc<App>,
    client_ws: &mut WebSocketStream<S>,
    _lang: &str,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use crate::app::voice_native::codex_transcribe;

    let target = match codex_transcribe::prepare(app).await {
        Ok(target) => target,
        Err(err) => return send_ws_error(client_ws, err.code, &err.message).await,
    };
    if client_ws
        .send(Message::Text(
            json!({"type": "ready", "provider": "codex", "sampleRate": WHISPER_WS_SAMPLE_RATE})
                .to_string()
                .into(),
        ))
        .await
        .is_err()
    {
        return false;
    }

    let mut pending_byte: Option<u8> = None;
    let mut pcm_buf: Vec<u8> = Vec::new();
    let mut has_speech = false;
    let mut last_transcribed_len: usize = 0;
    let mut last_text = String::new();
    let mut silent_ms: u64 = 0;
    let mut speech_since_last_pause = false;

    type CodexTask = (
        usize,
        bool,
        tokio::task::JoinHandle<Result<String, codex_transcribe::CodexTranscribeError>>,
    );
    let mut inflight: Option<CodexTask> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_dispatch_at = tokio::time::Instant::now();

    async fn transcribe_pcm_codex(
        target: &codex_transcribe::CodexTranscribeTarget,
        pcm: &[u8],
    ) -> Result<String, codex_transcribe::CodexTranscribeError> {
        let trimmed = trim_pcm16_silence(pcm, WHISPER_WS_SAMPLE_RATE);
        if trimmed.is_empty() {
            return Ok(String::new());
        }
        let wav = pcm16_to_wav(WHISPER_WS_SAMPLE_RATE, trimmed);
        codex_transcribe::transcribe_target_audio(target, "audio/wav", &wav).await
    }

    loop {
        tokio::select! {
            result = async {
                (&mut inflight.as_mut().expect("guarded by if").2).await
            }, if inflight.is_some() => {
                let (snap_len, is_pause_final, _) = inflight.take().expect("guarded by if");
                match result {
                    Ok(Ok(text)) => {
                        last_transcribed_len = snap_len;
                        if !text.is_empty() {
                            last_text = text.clone();
                            let kind = if is_pause_final { "final" } else { "partial" };
                            if client_ws
                                .send(Message::Text(
                                    json!({"type": kind, "text": text}).to_string().into(),
                                ))
                                .await
                                .is_err()
                            {
                                return false;
                            }
                        }
                    }
                    Ok(Err(err)) => {
                        eprintln!(
                            "[multicc/voice] codex partial transcription failed: {} {}",
                            err.code, err.message
                        );
                    }
                    Err(_) => {}
                }
            }
            _ = tick.tick() => {
                if inflight.is_none() && has_speech && pcm_buf.len() > last_transcribed_len {
                    let new_bytes = pcm_buf.len() - last_transcribed_len;
                    let pause_ready = speech_since_last_pause && silent_ms >= WHISPER_WS_PAUSE_MS;
                    let periodic_ready = new_bytes >= WHISPER_WS_MIN_NEW_BYTES
                        && last_dispatch_at.elapsed() >= Duration::from_millis(WHISPER_WS_PARTIAL_INTERVAL_MS);
                    if pause_ready || periodic_ready {
                        if pause_ready {
                            speech_since_last_pause = false;
                        }
                        last_dispatch_at = tokio::time::Instant::now();
                        let snap = pcm_buf.clone();
                        let snap_len = snap.len();
                        let target = target.clone();
                        let task = tokio::spawn(async move {
                            transcribe_pcm_codex(&target, &snap).await
                        });
                        inflight = Some((snap_len, pause_ready, task));
                    }
                }
            }
            frame = client_ws.next() => {
                match frame {
                    Some(Ok(Message::Binary(raw))) => {
                        let aligned = align_pcm16(&mut pending_byte, &raw);
                        if !aligned.is_empty() {
                            let chunk_ms = (aligned.len() as u64) * 1000 / ((WHISPER_WS_SAMPLE_RATE as u64) * 2);
                            if pcm16_has_speech(&aligned) {
                                has_speech = true;
                                speech_since_last_pause = true;
                                silent_ms = 0;
                            } else if has_speech {
                                silent_ms = silent_ms.saturating_add(chunk_ms.max(20));
                            }
                            if pcm_buf.len().saturating_add(aligned.len()) <= WHISPER_WS_MAX_PCM_BYTES {
                                pcm_buf.extend_from_slice(&aligned);
                            }
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            match parsed.get("type").and_then(Value::as_str) {
                                Some("stop") => {
                                    let mut final_error: Option<codex_transcribe::CodexTranscribeError> = None;
                                    if let Some((snap_len, _, handle)) = inflight.take() {
                                        if snap_len == pcm_buf.len() {
                                            match handle.await {
                                                Ok(Ok(t)) => {
                                                    last_transcribed_len = snap_len;
                                                    if !t.is_empty() {
                                                        last_text = t;
                                                    }
                                                }
                                                Ok(Err(err)) => final_error = Some(err),
                                                Err(_) => {}
                                            }
                                        } else {
                                            handle.abort();
                                        }
                                    }
                                    if has_speech && pcm_buf.len() > last_transcribed_len {
                                        match transcribe_pcm_codex(&target, &pcm_buf).await {
                                            Ok(t) => {
                                                if !t.is_empty() {
                                                    last_text = t;
                                                }
                                            }
                                            Err(err) => {
                                                if last_text.is_empty() {
                                                    final_error = Some(err);
                                                }
                                            }
                                        }
                                    }
                                    if last_text.is_empty() {
                                        if let Some(err) = final_error {
                                            return send_ws_error(client_ws, err.code, &err.message).await;
                                        }
                                    }
                                    if !last_text.is_empty()
                                        && client_ws
                                            .send(Message::Text(
                                                json!({"type": "final", "text": last_text})
                                                    .to_string()
                                                    .into(),
                                            ))
                                            .await
                                            .is_err()
                                    {
                                        return false;
                                    }
                                    return client_ws
                                        .send(Message::Text(
                                            json!({"type": "done", "text": last_text})
                                                .to_string()
                                                .into(),
                                        ))
                                        .await
                                        .is_ok();
                                }
                                Some("cancel") => {
                                    if let Some((_, _, handle)) = inflight.take() {
                                        handle.abort();
                                    }
                                    return client_ws
                                        .send(Message::Text(
                                            json!({"type": "done", "text": "", "cancelled": true})
                                                .to_string()
                                                .into(),
                                        ))
                                        .await
                                        .is_ok();
                                }
                                Some("ping") => {
                                    let _ = client_ws
                                        .send(Message::Text(
                                            json!({"type": "pong"}).to_string().into(),
                                        ))
                                        .await;
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = client_ws.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        if let Some((_, _, handle)) = inflight.take() {
                            handle.abort();
                        }
                        return false;
                    }
                    _ => {}
                }
            }
        }
    }
}

pub(super) const LOCAL_WS_SAMPLE_RATE: u32 = 16_000;
pub(super) const LOCAL_WS_TICK_MS: u64 = 80;
pub(super) const LOCAL_WS_PARTIAL_INTERVAL_MS: u64 = 700;
pub(super) const LOCAL_WS_MIN_NEW_BYTES: usize = 9_600; // 0.3s @ 16kHz 16-bit mono
pub(super) const LOCAL_WS_PAUSE_MS: u64 = 450;
pub(super) const LOCAL_WS_PREROLL_BYTES: usize = 3_200; // 100ms @ 16kHz 16-bit mono
pub(super) const LOCAL_WS_MAX_SEGMENT_BYTES: usize = 28 * 32_000; // 28s safety cap (< SenseVoice 30s window)
pub(super) const SHORT_FOREIGN_HALLUCINATION_MAX_VOICED_MS: u64 = 350;

pub(super) type LocalTask = (usize, bool, tokio::task::JoinHandle<Result<String, String>>);
