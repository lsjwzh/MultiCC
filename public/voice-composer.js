(function attachMultiCCVoiceComposer(global) {
  'use strict';

  // One-shot voice input shared by Chat and Air. A recording is sent to the
  // STT endpoint once, then the caller chooses one of two outcomes: insert the
  // transcript into the composer or insert it and submit the composer. There
  // is deliberately no streaming transcript, refine request, or extra edit
  // panel in this path.
  function createVoiceComposer(options) {
    const opts = options || {};
    const win = opts.window || global;
    const doc = opts.document || win.document;
    const nav = opts.navigator || win.navigator || {};
    const inputEl = opts.input;
    const micBtn = opts.micButton;
    const micToast = opts.micToast;
    const fetchFn = opts.fetch || (win.fetch && win.fetch.bind(win));
    const withToken = opts.withToken || (url => url);
    const hasNativeBridge = opts.hasNativeBridge === true;
    const installNativeBridgeCallbacks = opts.installNativeBridgeCallbacks !== false;
    const onCommit = typeof opts.onCommit === 'function' ? opts.onCommit : (() => {});
    const readiness = opts.readiness !== undefined ? opts.readiness
      : (win.MultiCCVoiceReadiness ? win.MultiCCVoiceReadiness.createVoiceReadiness({
        window: win, document: doc, fetch: fetchFn, withToken,
      }) : null);
    const hud = opts.hud || doc?.getElementById('voice-hud');
    const hudStatus = opts.hudStatus || doc?.getElementById('vh-status-text');
    const hudCancel = opts.hudCancel || doc?.getElementById('vh-cancel');
    const hudInsert = opts.hudInsert || doc?.getElementById('vh-insert');
    const hudSend = opts.hudSend || doc?.getElementById('vh-send');

    let mediaRecorder = null;
    let recordingStream = null;
    let audioChunks = [];
    let isRecording = false;
    let isTranscribing = false;
    let pendingMode = 'insert';
    let discardRecording = false;

    const showToast = text => {
      if (!micToast) return;
      micToast.textContent = text;
      micToast.classList.add('show');
    };
    const hideToast = () => micToast?.classList.remove('show');
    const setHud = (open, status) => {
      if (!hud) return;
      hud.classList.toggle('open', !!open);
      if (status && hudStatus) hudStatus.textContent = status;
    };
    const setInputValue = text => {
      if (!inputEl) return;
      inputEl.value = text;
      inputEl.style.height = 'auto';
      inputEl.style.height = Math.min(inputEl.scrollHeight, 120) + 'px';
    };
    const offerSetup = info => {
      if (!readiness) return false;
      if (info?.reason) readiness.show(info);
      else readiness.check().then(result => { if (result && !result.ready) readiness.show(result); });
      return true;
    };
    const stopTracks = () => {
      if (recordingStream) {
        recordingStream.getTracks().forEach(track => track.stop());
        recordingStream = null;
      }
    };
    const resetUi = () => {
      isRecording = false;
      isTranscribing = false;
      micBtn?.classList.remove('recording', 'processing');
      hideToast();
      setHud(false);
      if (hudInsert) hudInsert.disabled = false;
      if (hudSend) hudSend.disabled = false;
      if (hudCancel) hudCancel.disabled = false;
    };

    async function uploadAudioForSTT(blob, mode = pendingMode) {
      if (!fetchFn || !blob || !blob.size) return false;
      isTranscribing = true;
      micBtn?.classList.remove('recording');
      micBtn?.classList.add('processing');
      if (hudInsert) hudInsert.disabled = true;
      if (hudSend) hudSend.disabled = true;
      if (hudCancel) hudCancel.disabled = true;
      setHud(true, '转写中…');
      showToast('Transcribing...');
      try {
        const form = new win.FormData();
        form.append('file', blob, 'recording.webm');
        const response = await fetchFn(withToken('/api/voice/stt'), { method: 'POST', body: form });
        const result = await response.json().catch(() => ({}));
        if (result?.code === 'voice_not_ready' && offerSetup(result.readiness)) {
          resetUi();
          return false;
        }
        if (!response.ok) throw new Error(result.error || result.message || `HTTP ${response.status}`);
        const text = String(result.text || '').trim();
        if (!text) {
          showToast('No speech detected');
          win.setTimeout(resetUi, 1800);
          return false;
        }
        setInputValue(text);
        if (mode === 'send') onCommit(text, { inputSource: 'voice', raw: text });
        else inputEl?.focus();
        resetUi();
        return true;
      } catch (error) {
        showToast('STT failed: ' + (error.message || error));
        win.setTimeout(resetUi, 3000);
        return false;
      }
    }

    function startRecording() {
      if (isRecording || isTranscribing) return;
      pendingMode = 'insert';
      discardRecording = false;
      setHud(true, '聆听中');
      if (hasNativeBridge) {
        win.MultiCCBridge.startRecording();
        isRecording = true;
        micBtn?.classList.add('recording');
        return;
      }
      audioChunks = [];
      const Recorder = win.MediaRecorder;
      const mimeType = Recorder.isTypeSupported('audio/webm;codecs=opus')
        ? 'audio/webm;codecs=opus' : Recorder.isTypeSupported('audio/webm') ? 'audio/webm' : '';
      nav.mediaDevices.getUserMedia({ audio: true }).then(stream => {
        recordingStream = stream;
        mediaRecorder = new Recorder(stream, mimeType ? { mimeType } : {});
        mediaRecorder.ondataavailable = event => { if (event.data.size > 0) audioChunks.push(event.data); };
        mediaRecorder.onstop = () => {
          stopTracks();
          const blob = new win.Blob(audioChunks, { type: mediaRecorder.mimeType || 'audio/webm' });
          audioChunks = [];
          const mode = pendingMode;
          const discard = discardRecording;
          resetUi();
          if (!discard && blob.size > 0) uploadAudioForSTT(blob, mode);
        };
        mediaRecorder.start();
        isRecording = true;
        micBtn?.classList.add('recording');
      }).catch(error => {
        stopTracks();
        resetUi();
        showToast('Mic error: ' + error.message);
        win.setTimeout(hideToast, 3000);
      });
    }

    function stopRecording(mode = 'insert') {
      if (!isRecording) return;
      pendingMode = mode === 'send' ? 'send' : 'insert';
      if (hasNativeBridge) {
        isRecording = false;
        micBtn?.classList.remove('recording');
        setHud(true, '转写中…');
        try { win.MultiCCBridge.stopRecording(); } catch (_) { resetUi(); }
        return;
      }
      if (mediaRecorder && mediaRecorder.state !== 'inactive') mediaRecorder.stop();
      isRecording = false;
      micBtn?.classList.remove('recording');
    }

    function cancelRecording() {
      discardRecording = true;
      if (hasNativeBridge && isRecording) {
        try { win.MultiCCBridge.stopRecording(); } catch (_) {}
      } else if (mediaRecorder && mediaRecorder.state !== 'inactive') {
        mediaRecorder.stop();
      }
      audioChunks = [];
      stopTracks();
      resetUi();
    }

    function bindVoice() {
      if (installNativeBridgeCallbacks) {
        win.__multiccRecStarted = () => {};
        win.__multiccRecReady = async () => {
          if (discardRecording) { resetUi(); return; }
          isRecording = false;
          const mode = pendingMode;
          setHud(true, '转写中…');
          try {
            const response = await fetchFn('/__recording');
            await uploadAudioForSTT(await response.blob(), mode);
          } catch (error) {
            showToast('Record error: ' + error.message);
            win.setTimeout(resetUi, 3000);
          }
        };
        win.__multiccRecError = message => {
          resetUi();
          showToast('Record error: ' + message);
          win.setTimeout(hideToast, 3000);
        };
      }
      hudCancel?.addEventListener('click', cancelRecording);
      hudInsert?.addEventListener('click', () => stopRecording('insert'));
      hudSend?.addEventListener('click', () => stopRecording('send'));
      const canRecord = hasNativeBridge || (!!win.MediaRecorder && !!nav.mediaDevices);
      if (!micBtn) return;
      if (!canRecord) {
        micBtn.disabled = true;
        micBtn.title = 'Recording not supported (needs HTTPS)';
        return;
      }
      readiness?.check();
      micBtn.onclick = () => {
        if (isTranscribing) return;
        if (isRecording) stopRecording('insert');
        else if (readiness) readiness.ensureReady().then(ok => { if (ok !== false) startRecording(); });
        else startRecording();
      };
    }

    if (opts.autoBind !== false) bindVoice();
    const unsupported = () => {};
    return Object.freeze({
      bindVoice, startRecording, stopRecording, uploadAudioForSTT,
      startStreamingVoice: unsupported, commitStreamingVoice: () => stopRecording('send'),
      cancelStreamingVoice: cancelRecording, showVoicePanel: unsupported,
      closeVoicePanel: cancelRecording,
      useVoiceText: text => { setInputValue(text || ''); inputEl?.focus(); },
      fetchRefined: unsupported,
    });
  }

  global.MultiCCVoiceComposer = Object.freeze({ createVoiceComposer });
})(window);
