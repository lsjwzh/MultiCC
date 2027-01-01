(function attachMultiCCVoiceComposer(global) {
  'use strict';

  // Input-bar voice is a clip workflow. Real-time voice remains owned by the
  // separate call and SkyDive modules.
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
    const hudText = opts.hudRawText || doc?.getElementById('vh-raw-text');
    const hudStatus = opts.hudStatus || doc?.getElementById('vh-status-text');
    const hudCancel = opts.hudCancel || doc?.getElementById('vh-cancel');
    const hudInsert = opts.hudInsert || doc?.getElementById('vh-insert');
    const hudSend = opts.hudSend || doc?.getElementById('vh-send');

    let mediaRecorder = null;
    let recordingStream = null;
    let audioChunks = [];
    let isRecording = false;
    let uploading = false;
    let pendingText = '';
    let nativeResolve = null;
    let nativeReject = null;
    let discardNextNativeRecording = false;

    function t(key, fallback) {
      return typeof win.t === 'function' ? win.t(key) : fallback;
    }

    function showMicToast(text) {
      if (!micToast) return;
      micToast.textContent = text;
      micToast.classList.add('show');
    }

    function hideMicToast() { micToast?.classList.remove('show'); }

    function setHudStatus(text, done = false) {
      if (!hudStatus) return;
      hudStatus.textContent = text;
      hud?.classList.toggle('done', done);
    }

    function setHudText(text) {
      if (!hudText) return;
      hudText.textContent = text || '';
      if (hudText.dataset) hudText.dataset.placeholder = text ? '' : t('voiceRawPlaceholder', '录音中…');
    }

    function openHud() {
      hud?.classList.add('open');
      setHudText('');
      setHudStatus(t('voiceStatusListening', '录音中…'));
    }

    function closeHud() {
      hud?.classList.remove('open', 'done');
      setHudText('');
      pendingText = '';
    }

    function setInputValue(text) {
      if (!inputEl) return;
      inputEl.value = text;
      inputEl.style.height = 'auto';
      inputEl.style.height = Math.min(inputEl.scrollHeight, 120) + 'px';
    }

    function insertText(text) {
      const value = (text || '').trim();
      if (!value) return false;
      setInputValue(value);
      inputEl?.focus();
      closeHud();
      return true;
    }

    function offerSetup(info) {
      if (!readiness) return false;
      if (info?.reason) readiness.show(info);
      else readiness.check().then(result => { if (result && !result.ready) readiness.show(result); });
      return true;
    }

    function stopTracks() {
      recordingStream?.getTracks?.().forEach(track => track.stop());
      recordingStream = null;
    }

    function makeBrowserRecorder() {
      const Recorder = win.MediaRecorder;
      const preferred = Recorder.isTypeSupported?.('audio/webm;codecs=opus')
        ? 'audio/webm;codecs=opus'
        : Recorder.isTypeSupported?.('audio/webm') ? 'audio/webm' : '';
      return nav.mediaDevices.getUserMedia({ audio: true }).then(stream => {
        recordingStream = stream;
        audioChunks = [];
        mediaRecorder = new Recorder(stream, preferred ? { mimeType: preferred } : {});
        mediaRecorder.ondataavailable = event => {
          if (event.data?.size) audioChunks.push(event.data);
        };
        mediaRecorder.onerror = event => {
          stopTracks();
          isRecording = false;
          micBtn?.classList.remove('recording');
          showMicToast(event.error?.message || '录音失败');
        };
        mediaRecorder.onstop = () => {
          stopTracks();
        };
        mediaRecorder.start();
        isRecording = true;
      });
    }

    function startRecording() {
      if (isRecording || uploading) return Promise.resolve(false);
      if (!hasNativeBridge && (!win.MediaRecorder || !nav.mediaDevices?.getUserMedia)) {
        showMicToast(t('termRecordUnsupported', '当前环境不支持录音'));
        win.setTimeout(hideMicToast, 3000);
        return Promise.resolve(false);
      }
      openHud();
      micBtn?.classList.add('recording');
      if (hasNativeBridge) {
        try {
          win.MultiCCBridge.startRecording();
          isRecording = true;
          showMicToast(t('voiceRecordingHint', '录音中，点按钮结束。'));
          return Promise.resolve(true);
        } catch (error) {
          micBtn?.classList.remove('recording');
          closeHud();
          showMicToast(error.message || '无法开始录音');
          return Promise.resolve(false);
        }
      }
      return makeBrowserRecorder().then(() => {
        showMicToast(t('voiceRecordingHint', '录音中，点按钮结束。'));
        return true;
      }).catch(error => {
        isRecording = false;
        micBtn?.classList.remove('recording');
        closeHud();
        showMicToast(`${t('voiceMicDenied', '无法访问麦克风')} ${error.message || ''}`.trim());
        win.setTimeout(hideMicToast, 3000);
        return false;
      });
    }

    function stopRecording() {
      if (!isRecording) return Promise.resolve(null);
      micBtn?.classList.remove('recording');
      hideMicToast();
      if (hasNativeBridge) {
        const result = new Promise((resolve, reject) => {
          nativeResolve = resolve;
          nativeReject = reject;
        });
        try {
          win.MultiCCBridge.stopRecording();
        } catch (error) {
          isRecording = false;
          nativeReject?.(error);
          nativeResolve = nativeReject = null;
        }
        return result;
      }
      isRecording = false;
      if (!mediaRecorder || mediaRecorder.state === 'inactive') {
        stopTracks();
        return Promise.resolve(null);
      }
      return new Promise(resolve => {
        mediaRecorder.onstop = () => {
          const type = mediaRecorder.mimeType || 'audio/webm';
          const blob = new win.Blob(audioChunks, { type });
          audioChunks = [];
          stopTracks();
          resolve(blob);
        };
        mediaRecorder.stop();
      });
    }

    async function uploadAudioForSTT(blob, action) {
      if (!blob || !blob.size || !fetchFn || uploading) return '';
      uploading = true;
      micBtn?.classList.add('processing');
      setHudStatus(t('voiceTranscribing', '转写中…'));
      showMicToast(t('voiceTranscribing', '转写中…'));
      try {
        const form = new win.FormData();
        form.append('file', blob, 'recording.webm');
        const response = await fetchFn(withToken('/api/voice/stt'), { method: 'POST', body: form });
        const result = await response.json().catch(() => ({}));
        if (result.code === 'voice_not_ready' && offerSetup(result.readiness)) return '';
        if (!response.ok) throw new Error(result.error || result.text || `HTTP ${response.status}`);
        const text = (result.text || '').trim();
        if (!text) {
          setHudStatus(t('voiceEmpty', '没有识别到语音内容'), true);
          showMicToast(t('voiceEmpty', '没有识别到语音内容'));
          win.setTimeout(hideMicToast, 2000);
          return '';
        }
        pendingText = text;
        setHudText(text);
        setHudStatus(t('voiceTranscribeDone', '识别完成'), true);
        hideMicToast();
        if (action === 'insert') insertText(text);
        if (action === 'send') {
          setInputValue(text);
          closeHud();
          onCommit(text, { inputSource: 'voice', raw: text });
        }
        return text;
      } catch (error) {
        setHudStatus(`${t('voiceTranscribeFailed', '转写失败')} ${error.message || ''}`.trim(), true);
        showMicToast(`${t('voiceTranscribeFailed', '转写失败')} ${error.message || ''}`.trim());
        win.setTimeout(hideMicToast, 4000);
        return '';
      } finally {
        uploading = false;
        micBtn?.classList.remove('processing');
      }
    }

    async function finishRecording(action) {
      if (uploading) return;
      if (pendingText) {
        if (action === 'insert') insertText(pendingText);
        if (action === 'send') {
          const text = pendingText;
          setInputValue(text);
          closeHud();
          onCommit(text, { inputSource: 'voice', raw: text });
        }
        return;
      }
      if (!isRecording) return;
      const blob = await stopRecording();
      if (blob) await uploadAudioForSTT(blob, action);
    }

    function cancelRecording() {
      discardNextNativeRecording = hasNativeBridge && isRecording;
      if (isRecording) {
        if (hasNativeBridge) {
          try { win.MultiCCBridge.stopRecording(); } catch (_) {}
          isRecording = false;
        } else {
          mediaRecorder?.stop?.();
          isRecording = false;
        }
      }
      stopTracks();
      micBtn?.classList.remove('recording', 'processing');
      hideMicToast();
      closeHud();
    }

    function bindNativeCallbacks() {
      win.__multiccRecStarted = () => {};
      win.__multiccRecReady = async () => {
        isRecording = false;
        micBtn?.classList.remove('recording');
        try {
          const response = await fetchFn('/__recording');
          const blob = await response.blob();
          if (discardNextNativeRecording) {
            discardNextNativeRecording = false;
            nativeResolve?.(null);
          } else {
            nativeResolve?.(blob);
          }
        } catch (error) {
          nativeReject?.(error);
        } finally {
          nativeResolve = nativeReject = null;
        }
      };
      win.__multiccRecError = message => {
        isRecording = false;
        micBtn?.classList.remove('recording', 'processing');
        nativeReject?.(new Error(message || 'recording failed'));
        nativeResolve = nativeReject = null;
      };
    }

    function bindVoice() {
      if (installNativeBridgeCallbacks) bindNativeCallbacks();
      hudCancel?.addEventListener('click', cancelRecording);
      hudInsert?.addEventListener('click', () => { void finishRecording('insert'); });
      hudSend?.addEventListener('click', () => { void finishRecording('send'); });
      if (!micBtn) return;
      const canRecord = hasNativeBridge || (!!win.MediaRecorder && !!nav.mediaDevices?.getUserMedia);
      if (!canRecord) {
        micBtn.disabled = true;
        micBtn.title = t('termRecordUnsupported', '当前环境不支持录音');
        return;
      }
      readiness?.check?.();
      micBtn.onclick = () => {
        if (uploading) return;
        if (isRecording) void finishRecording();
        else void startRecording();
      };
    }

    // Compatibility names remain for callers written against the old module.
    // They all use the clip workflow above and never open a streaming socket.
    const startStreamingVoice = startRecording;
    const commitStreamingVoice = () => finishRecording('send');
    const cancelStreamingVoice = cancelRecording;
    const showVoicePanel = text => {
      openHud();
      pendingText = (text || '').trim();
      setHudText(pendingText);
      setHudStatus(t('voiceTranscribeDone', '识别完成'), true);
    };
    const closeVoicePanel = closeHud;
    const useVoiceText = insertText;
    const fetchRefined = () => Promise.resolve('');

    if (opts.autoBind !== false) bindVoice();

    return Object.freeze({
      bindVoice, startRecording, stopRecording, uploadAudioForSTT,
      startStreamingVoice, commitStreamingVoice, cancelStreamingVoice,
      showVoicePanel, closeVoicePanel, useVoiceText, fetchRefined,
    });
  }

  global.MultiCCVoiceComposer = Object.freeze({ createVoiceComposer });
})(window);
