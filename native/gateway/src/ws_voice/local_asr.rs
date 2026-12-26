use super::*;

pub(super) fn should_dispatch_local_partial(
    segment_len: usize,
    last_partial_len: usize,
    segment_emitted_partial: bool,
    elapsed_since_dispatch: Duration,
) -> bool {
    if segment_len < LOCAL_WS_MIN_NEW_BYTES {
        return false;
    }
    let new_bytes = segment_len.saturating_sub(last_partial_len);
    if new_bytes < LOCAL_WS_MIN_NEW_BYTES {
        return false;
    }
    if !segment_emitted_partial {
        return true;
    }
    elapsed_since_dispatch >= Duration::from_millis(LOCAL_WS_PARTIAL_INTERVAL_MS)
}

pub(super) fn is_kana_or_hangul(c: char) -> bool {
    matches!(
        c,
        '\u{3040}'..='\u{30FF}' // Hiragana & Katakana
            | '\u{31F0}'..='\u{31FF}' // Katakana Phonetic Extensions
            | '\u{FF65}'..='\u{FF9F}' // Halfwidth Katakana
            | '\u{AC00}'..='\u{D7AF}' // Hangul Syllables
            | '\u{1100}'..='\u{11FF}' // Hangul Jamo
            | '\u{3130}'..='\u{318F}' // Hangul Compatibility Jamo
    )
}

pub(super) fn is_hallucination_ignorable_punct(c: char) -> bool {
    c.is_whitespace()
        || c.is_ascii_punctuation()
        || matches!(
            c,
            '。' | '，'
                | '！'
                | '？'
                | '、'
                | '；'
                | '：'
                | '「'
                | '」'
                | '『'
                | '』'
                | '（'
                | '）'
                | '【'
                | '】'
                | '《'
                | '》'
                | '…'
                | '—'
                | '·'
                | '～'
        )
}

/// Strip isolated short Japanese kana / Korean Hangul phantom hallucinations
/// (e.g. `いよ。`, `あ。`, `아.`) produced by SenseVoice `language="auto"` on
/// brief trailing breaths (< 350ms voiced audio) when the client requested `zh`.
/// Leaves Chinese, English, longer utterances, and non-`zh` clients untouched.
pub(super) fn filter_short_foreign_hallucination(
    text: &str,
    voiced_ms: u64,
    client_lang: &str,
) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() || voiced_ms >= SHORT_FOREIGN_HALLUCINATION_MAX_VOICED_MS {
        return trimmed.to_owned();
    }
    let lang = client_lang.trim().to_ascii_lowercase();
    let is_zh = lang == "zh" || lang.starts_with("zh-") || lang.starts_with("zh_");
    if !is_zh {
        return trimmed.to_owned();
    }
    let core: Vec<char> = trimmed
        .chars()
        .filter(|c| !is_hallucination_ignorable_punct(*c))
        .collect();
    if !core.is_empty() && core.len() <= 3 && core.iter().all(|c| is_kana_or_hangul(*c)) {
        return String::new();
    }
    trimmed.to_owned()
}

pub(super) fn join_transcript_segments(base: &str, addition: &str) -> String {
    let left = base.trim();
    let right = addition.trim();
    if left.is_empty() {
        return right.to_owned();
    }
    if right.is_empty() {
        return left.to_owned();
    }
    let needs_space = left
        .chars()
        .last()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        && right
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric());
    if needs_space {
        format!("{left} {right}")
    } else {
        format!("{left}{right}")
    }
}

pub(super) fn spawn_local_transcribe_task(
    app: &App,
    pcm: &[u8],
    client_lang: &str,
) -> Option<tokio::task::JoinHandle<Result<String, String>>> {
    let (trimmed, voiced_ms) = trim_pcm16_silence_with_stats(pcm, LOCAL_WS_SAMPLE_RATE);
    if trimmed.is_empty() {
        return None;
    }
    let owned = trimmed.to_vec();
    let lang = client_lang.to_owned();
    let local_asr = Arc::clone(&app.voice_native.local_asr);
    let settings = Arc::clone(&app.voice_native.settings);
    let installer = Arc::clone(&app.voice_native.asr_installer);
    Some(tokio::task::spawn_blocking(move || {
        local_asr
            .transcribe_pcm16_trimmed_blocking(&owned, LOCAL_WS_SAMPLE_RATE, &settings, &installer)
            .map(|r| filter_short_foreign_hallucination(&r.text, voiced_ms, &lang))
    }))
}

pub(super) async fn transcribe_pcm_local(
    app: &App,
    pcm: Vec<u8>,
    client_lang: &str,
) -> Result<String, String> {
    let Some(task) = spawn_local_transcribe_task(app, &pcm, client_lang) else {
        return Ok(String::new());
    };
    task.await.map_err(|e| format!("本地 ASR 线程异常: {e}"))?
}

#[allow(clippy::too_many_arguments)]
pub(super) fn try_dispatch_local_task(
    app: &App,
    lang: &str,
    inflight: &mut Option<LocalTask>,
    segment_has_speech: &mut bool,
    segment_buf: &mut Vec<u8>,
    preroll_buf: &mut Vec<u8>,
    speech_since_pause: &mut bool,
    silent_ms: &mut u64,
    last_partial_len: &mut usize,
    segment_emitted_partial: &mut bool,
    current_partial: &mut String,
    last_dispatch_at: &mut tokio::time::Instant,
) {
    if inflight.is_some() || !*segment_has_speech || segment_buf.is_empty() {
        return;
    }
    let force_commit = segment_buf.len() >= LOCAL_WS_MAX_SEGMENT_BYTES;
    let pause_commit = *speech_since_pause && *silent_ms >= LOCAL_WS_PAUSE_MS;

    if pause_commit || force_commit {
        let snap = std::mem::take(segment_buf);
        let snap_len = snap.len();
        preroll_buf.clear();
        *segment_has_speech = false;
        *speech_since_pause = false;
        *silent_ms = 0;
        *last_partial_len = 0;
        *segment_emitted_partial = false;
        *last_dispatch_at = tokio::time::Instant::now();
        if let Some(task) = spawn_local_transcribe_task(app, &snap, lang) {
            *inflight = Some((snap_len, true, task));
        } else {
            current_partial.clear();
        }
    } else if should_dispatch_local_partial(
        segment_buf.len(),
        *last_partial_len,
        *segment_emitted_partial,
        last_dispatch_at.elapsed(),
    ) {
        let snap_len = segment_buf.len();
        *last_dispatch_at = tokio::time::Instant::now();
        if let Some(task) = spawn_local_transcribe_task(app, segment_buf, lang) {
            *inflight = Some((snap_len, false, task));
        } else {
            *last_partial_len = snap_len;
        }
    }
}

/// In-process local offline SenseVoice ASR over WebSocket:
/// streams 16kHz PCM16, emits immediate first partial + ~700ms live `partial`
/// updates while speaking, commits segments on 450ms silence pauses (`final`),
/// and flushes immediately on `stop` (~50-100ms latency, zero network hop).
pub(super) async fn run_local_turn<S>(
    app: &App,
    client_ws: &mut WebSocketStream<S>,
    lang: &str,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    if !app
        .voice_native
        .local_asr
        .is_available(&app.voice_native.settings, &app.voice_native.asr_installer)
    {
        return send_ws_error(
            client_ws,
            "local_asr_unavailable",
            "本地离线 ASR 未就绪（模型文件未下载或未找到 sherpa-onnx 原生库）",
        )
        .await;
    }

    if client_ws
        .send(Message::Text(
            json!({"type": "ready", "provider": "local", "sampleRate": LOCAL_WS_SAMPLE_RATE})
                .to_string()
                .into(),
        ))
        .await
        .is_err()
    {
        return false;
    }

    let mut pending_byte: Option<u8> = None;
    let mut preroll_buf: Vec<u8> = Vec::new();
    let mut segment_buf: Vec<u8> = Vec::new();
    let mut segment_has_speech = false;
    let mut segment_emitted_partial = false;
    let mut last_partial_len: usize = 0;
    let mut committed_text = String::new();
    let mut current_partial = String::new();
    let mut silent_ms: u64 = 0;
    let mut speech_since_pause = false;

    let mut inflight: Option<LocalTask> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(LOCAL_WS_TICK_MS));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_dispatch_at = tokio::time::Instant::now();

    loop {
        tokio::select! {
            result = async {
                (&mut inflight.as_mut().expect("guarded by if").2).await
            }, if inflight.is_some() => {
                let (snap_len, is_commit, _) = inflight.take().expect("guarded by if");
                match result {
                    Ok(Ok(text)) => {
                        if is_commit {
                            current_partial.clear();
                            if !text.is_empty() {
                                committed_text = join_transcript_segments(&committed_text, &text);
                                if client_ws
                                    .send(Message::Text(
                                        json!({"type": "final", "text": committed_text})
                                            .to_string()
                                            .into(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    return false;
                                }
                            }
                        } else {
                            last_partial_len = snap_len;
                            if !text.is_empty() {
                                segment_emitted_partial = true;
                                current_partial = text;
                                let combined =
                                    join_transcript_segments(&committed_text, &current_partial);
                                if client_ws
                                    .send(Message::Text(
                                        json!({"type": "partial", "text": combined})
                                            .to_string()
                                            .into(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    return false;
                                }
                            }
                        }
                    }
                    Ok(Err(err)) => {
                        eprintln!("[multicc/ws-voice] Local ASR error: {err}");
                        if committed_text.is_empty() && current_partial.is_empty() {
                            return send_ws_error(client_ws, "local_asr_error", &err).await;
                        }
                    }
                    Err(_) => {}
                }
                try_dispatch_local_task(
                    app,
                    lang,
                    &mut inflight,
                    &mut segment_has_speech,
                    &mut segment_buf,
                    &mut preroll_buf,
                    &mut speech_since_pause,
                    &mut silent_ms,
                    &mut last_partial_len,
                    &mut segment_emitted_partial,
                    &mut current_partial,
                    &mut last_dispatch_at,
                );
            }
            _ = tick.tick() => {
                try_dispatch_local_task(
                    app,
                    lang,
                    &mut inflight,
                    &mut segment_has_speech,
                    &mut segment_buf,
                    &mut preroll_buf,
                    &mut speech_since_pause,
                    &mut silent_ms,
                    &mut last_partial_len,
                    &mut segment_emitted_partial,
                    &mut current_partial,
                    &mut last_dispatch_at,
                );
            }
            frame = client_ws.next() => {
                match frame {
                    Some(Ok(Message::Binary(raw))) => {
                        let aligned = align_pcm16(&mut pending_byte, &raw);
                        if !aligned.is_empty() {
                            let chunk_ms = (aligned.len() as u64) * 1000
                                / ((LOCAL_WS_SAMPLE_RATE as u64) * 2);
                            if pcm16_has_speech(&aligned) {
                                if !segment_has_speech {
                                    segment_buf.extend_from_slice(&preroll_buf);
                                    preroll_buf.clear();
                                }
                                segment_has_speech = true;
                                speech_since_pause = true;
                                silent_ms = 0;
                            } else if segment_has_speech {
                                silent_ms = silent_ms.saturating_add(chunk_ms.max(20));
                            } else {
                                preroll_buf.extend_from_slice(&aligned);
                                if preroll_buf.len() > LOCAL_WS_PREROLL_BYTES {
                                    let excess = (preroll_buf.len() - LOCAL_WS_PREROLL_BYTES) & !1;
                                    preroll_buf.drain(..excess);
                                }
                            }
                            if segment_has_speech
                                && segment_buf.len().saturating_add(aligned.len())
                                    <= LOCAL_WS_MAX_SEGMENT_BYTES + 64_000
                            {
                                segment_buf.extend_from_slice(&aligned);
                            }
                            try_dispatch_local_task(
                                app,
                                lang,
                                &mut inflight,
                                &mut segment_has_speech,
                                &mut segment_buf,
                                &mut preroll_buf,
                                &mut speech_since_pause,
                                &mut silent_ms,
                                &mut last_partial_len,
                                &mut segment_emitted_partial,
                                &mut current_partial,
                                &mut last_dispatch_at,
                            );
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            match parsed.get("type").and_then(Value::as_str) {
                                Some("stop") => {
                                    // Await inflight commit so we don't lose an earlier pause segment.
                                    if let Some((snap_len, is_commit, handle)) = inflight.take() {
                                        if is_commit {
                                            current_partial.clear();
                                            if let Ok(Ok(t)) = handle.await {
                                                if !t.is_empty() {
                                                    committed_text =
                                                        join_transcript_segments(&committed_text, &t);
                                                }
                                            }
                                        } else if snap_len == segment_buf.len() {
                                            if let Ok(Ok(t)) = handle.await {
                                                last_partial_len = snap_len;
                                                if !t.is_empty() {
                                                    current_partial = t;
                                                }
                                            }
                                        } else {
                                            handle.abort();
                                        }
                                    }

                                    if segment_has_speech
                                        && segment_buf.len() > last_partial_len
                                        && segment_buf.len() >= 3200
                                    {
                                        match transcribe_pcm_local(app, segment_buf, lang).await {
                                            Ok(t) => {
                                                if !t.is_empty() {
                                                    committed_text =
                                                        join_transcript_segments(&committed_text, &t);
                                                    current_partial.clear();
                                                }
                                            }
                                            Err(err)
                                                if committed_text.is_empty()
                                                    && current_partial.is_empty() =>
                                            {
                                                return send_ws_error(
                                                    client_ws,
                                                    "local_asr_error",
                                                    &err,
                                                )
                                                .await;
                                            }
                                            Err(_) => {}
                                        }
                                    } else if !current_partial.is_empty() {
                                        committed_text = join_transcript_segments(
                                            &committed_text,
                                            &current_partial,
                                        );
                                        current_partial.clear();
                                    }

                                    if !committed_text.is_empty()
                                        && client_ws
                                            .send(Message::Text(
                                                json!({"type": "final", "text": committed_text})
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
                                            json!({"type": "done", "text": committed_text})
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
                                    let send_res = client_ws
                                        .send(Message::Text(
                                            json!({"type": "pong"}).to_string().into(),
                                        ))
                                        .await;
                                    if send_res.is_err() {
                                        if let Some((_, _, handle)) = inflight.take() {
                                            handle.abort();
                                        }
                                        return false;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if client_ws.send(Message::Pong(payload)).await.is_err() {
                            if let Some((_, _, handle)) = inflight.take() {
                                handle.abort();
                            }
                            return false;
                        }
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
