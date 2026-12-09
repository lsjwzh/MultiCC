/* Streaming voice dictation client.
 * Captures mic → downsamples to PCM16 (AudioWorklet) → streams over /ws/voice →
 * receives incremental (partial) + finalized transcript so text appears live.
 *
 * Usage:
 *   const vs = new VoiceStream({
 *     wsUrl, // or { wsUrlFactory: () => multiccWsUrl(base), poolKey: base }
 *     provider, lang,
 *     onReady, onText(fullText, isFinal), onDone(finalText), onError(msg)
 *   });
 *   await vs.start();   // opens mic + ws, begins streaming
 *   vs.stop();          // user released mic → flush + finalize
 *   vs.abort();         // cancel without finalizing
 */
(function () {
  'use strict';

  const DEFAULT_SAMPLE_RATE = 16000;
  const MAX_PREBUFFER_SECONDS = 5;
  const MAX_PREBUFFER_BYTES = DEFAULT_SAMPLE_RATE * 2 * MAX_PREBUFFER_SECONDS;
  const FLUSH_CHUNK_BYTES = 6400; // 200ms at 16kHz PCM16 (always even)
  const WORKLET_FLUSH_TIMEOUT_MS = 50;
  const WS_IDLE_TTL_MS = 90000;
  const AC_IDLE_SUSPEND_MS = 90000;

  // 这个模块被 index / chat / test-voice-realtime 三处加载，自己不带头词典：页面
  // 挂了 i18n.js 就借用它的 t，没挂（测试页）就退回中文原文，免得为了两句话再复制一份。
  function voiceTr(key, fallback) {
    const translate = typeof window !== 'undefined' ? window.t : undefined;
    const text = typeof translate === 'function' ? translate(key) : key;
    return text === key ? fallback : text;
  }

  function resolveWorkletUrl() {
    if (typeof window !== 'undefined' && typeof window.withToken === 'function') {
      return window.withToken('/voice-worklet.js');
    }
    if (typeof withToken === 'function') {
      return withToken('/voice-worklet.js');
    }
    return '/voice-worklet.js';
  }

  // ── Shared AudioContext + AudioWorklet cache ──────────────────────────────
  let _sharedAc = null;
  let _sharedWorkletUrl = null;
  let _sharedWorkletPromise = null;
  let _activeCaptures = 0;
  let _acIdleTimer = null;

  function cancelAcIdleSuspend() {
    if (_acIdleTimer) {
      clearTimeout(_acIdleTimer);
      _acIdleTimer = null;
    }
  }

  function scheduleAcIdleSuspend() {
    cancelAcIdleSuspend();
    if (_activeCaptures > 0 || !_sharedAc || _sharedAc.state !== 'running') return;
    _acIdleTimer = setTimeout(() => {
      _acIdleTimer = null;
      if (_activeCaptures === 0 && _sharedAc && _sharedAc.state === 'running') {
        try { _sharedAc.suspend(); } catch (_) {}
      }
    }, AC_IDLE_SUSPEND_MS);
  }

  async function getSharedAudioContext() {
    cancelAcIdleSuspend();
    const Ctor = (typeof window !== 'undefined')
      ? (window.AudioContext || window.webkitAudioContext)
      : (typeof AudioContext !== 'undefined' ? AudioContext : null);
    if (!Ctor) throw new Error('AudioContext unavailable');

    const workletUrl = resolveWorkletUrl();
    if (!_sharedAc || _sharedAc.state === 'closed') {
      _sharedAc = new Ctor();
      _sharedWorkletUrl = null;
      _sharedWorkletPromise = null;
    }
    const ac = _sharedAc;

    const resumeP = ac.state === 'suspended'
      ? ac.resume().catch(() => {})
      : Promise.resolve();

    if (!_sharedWorkletPromise || _sharedWorkletUrl !== workletUrl) {
      _sharedWorkletUrl = workletUrl;
      const loadP = ac.audioWorklet.addModule(workletUrl).catch((err) => {
        if (_sharedWorkletPromise === loadP) {
          _sharedWorkletPromise = null;
          _sharedWorkletUrl = null;
        }
        throw err;
      });
      _sharedWorkletPromise = loadP;
    }

    await Promise.all([resumeP, _sharedWorkletPromise]);
    return ac;
  }

  // ── Warm /ws/voice WebSocket idle pool ────────────────────────────────────
  // Keyed by normalized endpoint URL (stripping per-request one-time `ticket` /
  // `token` query params) so consecutive VoiceStream turns reuse the open socket.
  const _wsPool = new Map();

  function wsPoolKey(wsUrl) {
    try {
      const base = (typeof location !== 'undefined' && location.href)
        ? location.href
        : 'http://localhost';
      const u = new URL(wsUrl, base);
      u.searchParams.delete('ticket');
      u.searchParams.delete('token');
      u.searchParams.sort();
      return u.toString();
    } catch (_) {
      return String(wsUrl || '')
        .replace(/([?&])(ticket|token)=[^&]*(&?)/g, (_, p1, _p2, p3) => (p3 ? p1 : ''))
        .replace(/[?&]$/, '');
    }
  }

  function clearWsHandlers(ws) {
    if (!ws) return;
    ws.onopen = null;
    ws.onmessage = null;
    ws.onerror = null;
    ws.onclose = null;
  }

  function evictIdleWs(key, ws, shouldClose) {
    const entry = _wsPool.get(key);
    if (entry && entry.ws === ws) {
      _wsPool.delete(key);
      if (entry.timer) clearTimeout(entry.timer);
    }
    clearWsHandlers(ws);
    if (shouldClose && ws && ws.readyState <= WebSocket.OPEN) {
      try { ws.close(); } catch (_) {}
    }
  }

  function takeIdleWs(key) {
    if (!key) return null;
    const entry = _wsPool.get(key);
    if (!entry) return null;
    _wsPool.delete(key);
    if (entry.timer) clearTimeout(entry.timer);
    const ws = entry.ws;
    clearWsHandlers(ws);
    if (ws && ws.readyState === WebSocket.OPEN) {
      return ws;
    }
    try { if (ws && ws.readyState <= WebSocket.OPEN) ws.close(); } catch (_) {}
    return null;
  }

  function releaseIdleWs(key, ws) {
    if (!key || !ws || ws.readyState !== WebSocket.OPEN) {
      clearWsHandlers(ws);
      try { if (ws && ws.readyState <= WebSocket.OPEN) ws.close(); } catch (_) {}
      return;
    }
    const existing = _wsPool.get(key);
    if (existing && existing.ws !== ws) {
      evictIdleWs(key, existing.ws, true);
    }
    clearWsHandlers(ws);
    ws.onclose = () => evictIdleWs(key, ws, false);
    ws.onerror = () => evictIdleWs(key, ws, true);
    ws.onmessage = (ev) => {
      try {
        const m = JSON.parse(ev.data);
        if (m && m.type === 'pong') return;
      } catch (_) {}
      // Unexpected traffic on an idle socket means server state diverged; drop it.
      evictIdleWs(key, ws, true);
    };
    const timer = setTimeout(() => evictIdleWs(key, ws, true), WS_IDLE_TTL_MS);
    _wsPool.set(key, { ws, timer });
  }

  // ── PCM16 buffer utilities ────────────────────────────────────────────────
  function concatPcm16(chunks) {
    if (chunks.length === 1) return chunks[0];
    let totalSamples = 0;
    for (let i = 0; i < chunks.length; i++) totalSamples += chunks[i].length;
    const merged = new Int16Array(totalSamples);
    let offset = 0;
    for (let i = 0; i < chunks.length; i++) {
      merged.set(chunks[i], offset);
      offset += chunks[i].length;
    }
    return merged;
  }

  function resamplePcm16(src, fromRate, toRate) {
    if (!src || src.length === 0 || fromRate === toRate) return src;
    const ratio = fromRate / toRate;
    const outLen = Math.max(1, Math.round(src.length / ratio));
    const dst = new Int16Array(outLen);
    const lastIdx = src.length - 1;
    for (let i = 0; i < outLen; i++) {
      const pos = i * ratio;
      const idx = Math.floor(pos);
      const frac = pos - idx;
      const s0 = src[idx < lastIdx ? idx : lastIdx];
      const s1 = src[idx + 1 < lastIdx ? idx + 1 : lastIdx];
      const v = s0 + (s1 - s0) * frac;
      dst[i] = v < -32768 ? -32768 : (v > 32767 ? 32767 : Math.round(v));
    }
    return dst;
  }

  function sendPcm16Chunks(ws, pcm) {
    if (!ws || ws.readyState !== WebSocket.OPEN || !pcm || pcm.byteLength === 0) return;
    const bytes = new Uint8Array(pcm.buffer, pcm.byteOffset, pcm.byteLength);
    if (bytes.byteLength <= FLUSH_CHUNK_BYTES) {
      ws.send(pcm.buffer.byteLength === pcm.byteLength
        ? pcm.buffer
        : pcm.buffer.slice(pcm.byteOffset, pcm.byteOffset + pcm.byteLength));
      return;
    }
    for (let off = 0; off < bytes.byteLength; off += FLUSH_CHUNK_BYTES) {
      const end = Math.min(off + FLUSH_CHUNK_BYTES, bytes.byteLength);
      ws.send(bytes.slice(off, end).buffer);
    }
  }

  class VoiceStream {
    constructor(opts) {
      this.opts = opts || {};
      this.ws = null;
      this.ac = null;
      this.node = null;
      this.source = null;
      this.sink = null;
      this.stream = null;
      this.started = false;
      this.closed = false;

      this._poolKey = null;
      this._captureRate = DEFAULT_SAMPLE_RATE;
      this._targetRate = null;
      this._streaming = false;
      this._preBuffer = [];
      this._preBufferBytes = 0;
      this._audioStopped = false;
      this._audioRefHeld = false;
      this._stopPending = false;
      this._stopRequested = false;
      this._flushingStop = false;
      this._flushTimer = null;
      this._abortResolve = null;
    }

    async start() {
      if (this.closed) return;
      const { wsUrl, wsUrlFactory, poolKey, provider = 'auto', lang = 'zh' } = this.opts;
      this._poolKey = poolKey
        ? wsPoolKey(poolKey)
        : (wsUrl ? wsPoolKey(wsUrl) : null);

      // Start mic + cached AudioWorklet capture immediately in parallel with
      // warm socket reuse or lazy ticket fetch + WS handshake.
      const captureP = this._startCaptureEarly();

      await new Promise((resolve, reject) => {
        let settled = false;
        let gotReady = false;

        const finishResolve = () => {
          if (!settled) {
            settled = true;
            this._abortResolve = null;
            resolve();
          }
        };
        const finishReject = (err) => {
          if (!settled) {
            settled = true;
            this._abortResolve = null;
            reject(err);
          }
        };
        this._abortResolve = finishResolve;

        // Fail fast if mic permission or AudioWorklet setup rejects before server 'ready'.
        captureP.catch((err) => {
          if (this.closed) return;
          finishReject(err);
          this._teardown(false);
        });

        const openFresh = () => {
          const connectWithUrl = (resolvedUrl) => {
            if (this.closed) return;
            if (!resolvedUrl) {
              const msg = voiceTr('voiceConnectFailed', '语音连接失败');
              if (this.opts.onError) this.opts.onError(msg);
              finishReject(new Error(msg));
              this._teardown(false);
              return;
            }
            if (!this._poolKey) {
              this._poolKey = wsPoolKey(resolvedUrl);
            }
            let freshWs;
            try {
              freshWs = new WebSocket(resolvedUrl);
            } catch (e) {
              if (this.opts.onError) this.opts.onError(voiceTr('voiceConnectFailed', '语音连接失败'));
              finishReject(e);
              this._teardown(false);
              return;
            }
            attachSocket(freshWs, false);
          };

          if (typeof wsUrlFactory === 'function') {
            let urlPromise;
            try {
              urlPromise = Promise.resolve(wsUrlFactory());
            } catch (err) {
              if (this.closed) return;
              const msg = voiceTr('voiceConnectFailed', '语音连接失败');
              if (this.opts.onError) this.opts.onError(msg);
              finishReject(err instanceof Error ? err : new Error(msg));
              this._teardown(false);
              return;
            }
            urlPromise.then(connectWithUrl, (err) => {
              if (this.closed) return;
              const msg = voiceTr('voiceConnectFailed', '语音连接失败');
              if (this.opts.onError) this.opts.onError(msg);
              finishReject(err instanceof Error ? err : new Error(msg));
              this._teardown(false);
            });
          } else {
            connectWithUrl(wsUrl);
          }
        };

        const attachSocket = (ws, isReused) => {
          if (this.closed) {
            clearWsHandlers(ws);
            try { if (ws.readyState <= WebSocket.OPEN) ws.close(); } catch (_) {}
            return;
          }
          this.ws = ws;
          ws.binaryType = 'arraybuffer';

          let fallbackTriggered = false;
          const fallbackToFresh = () => {
            if (fallbackTriggered || !isReused || gotReady || this.closed) return false;
            fallbackTriggered = true;
            clearWsHandlers(ws);
            if (this.ws === ws) this.ws = null;
            try { if (ws.readyState <= WebSocket.OPEN) ws.close(); } catch (_) {}
            openFresh();
            return true;
          };

          const sendStart = () => {
            if (this.closed || this.ws !== ws) return;
            try {
              ws.send(JSON.stringify({ type: 'start', provider, lang }));
            } catch (_) {
              if (!fallbackToFresh()) {
                if (this.opts.onError) this.opts.onError(voiceTr('voiceConnectFailed', '语音连接失败'));
                finishReject(new Error('ws error'));
                this._teardown(false);
              }
            }
          };

          ws.onmessage = async (ev) => {
            if (this.closed || this.ws !== ws) return;
            let m; try { m = JSON.parse(ev.data); } catch { return; }
            if (m.type === 'pong') return;

            if (m.type === 'ready') {
              gotReady = true;
              this._targetRate = m.sampleRate || DEFAULT_SAMPLE_RATE;
              try {
                await captureP;
              } catch (e) {
                finishReject(e);
                this._teardown(false);
                return;
              }
              if (this.closed || this.ws !== ws || ws.readyState !== WebSocket.OPEN) {
                return;
              }
              this._activateStreaming(ws, this._targetRate);
              finishResolve();
              if (this.opts.onReady) this.opts.onReady(m.provider);
            } else if (m.type === 'partial') {
              if (this.opts.onText) this.opts.onText(m.text || '', false);
            } else if (m.type === 'final') {
              if (this.opts.onText) this.opts.onText(m.text || '', true);
            } else if (m.type === 'done') {
              this._finish(true);
              if (this.opts.onDone) this.opts.onDone(m.text || '');
            } else if (m.type === 'error') {
              const msg = m.message || voiceTr('voiceAsrError', 'ASR 错误');
              if (this.opts.onError) this.opts.onError(msg, m.code);
              if (!settled) {
                const error = new Error(msg);
                if (m.code) error.code = m.code;
                finishReject(error);
              }
              this._teardown(false);
            }
          };

          ws.onerror = () => {
            if (this.closed || this.ws !== ws) return;
            if (fallbackToFresh()) return;
            if (this.opts.onError) this.opts.onError(voiceTr('voiceConnectFailed', '语音连接失败'));
            finishReject(new Error('ws error'));
            this._teardown(false);
          };

          ws.onclose = () => {
            if (this.closed || this.ws !== ws) return;
            if (fallbackToFresh()) return;
            if (!settled) {
              if (this.opts.onError) this.opts.onError(voiceTr('voiceConnectFailed', '语音连接失败'));
              finishReject(new Error('ws closed'));
            }
            this._teardown(false);
          };

          if (isReused) {
            if (ws.readyState === WebSocket.OPEN) {
              sendStart();
            } else {
              fallbackToFresh();
            }
          } else {
            ws.onopen = sendStart;
          }
        };

        const pooledWs = takeIdleWs(this._poolKey);
        if (pooledWs) {
          attachSocket(pooledWs, true);
        } else {
          openFresh();
        }
      });

      if (!this.closed) {
        this.started = true;
      }
    }

    async _startCaptureEarly() {
      const acP = getSharedAudioContext();
      const micP = navigator.mediaDevices.getUserMedia({
        audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true },
      });

      let ac, stream;
      try {
        [ac, stream] = await Promise.all([acP, micP]);
      } catch (err) {
        // If getUserMedia succeeded while AudioContext/worklet failed, release mic immediately.
        micP.then((s) => {
          try { s.getTracks().forEach(t => t.stop()); } catch (_) {}
        }, () => {});
        throw err;
      }

      if (this.closed || this._audioStopped || this._stopRequested) {
        try { stream.getTracks().forEach(t => t.stop()); } catch (_) {}
        return;
      }

      // If server 'ready' already arrived while getUserMedia was pending, use its exact rate.
      const rate = this._targetRate || DEFAULT_SAMPLE_RATE;
      this.ac = ac;
      this.stream = stream;
      this._acquireAudioRef();

      this.source = ac.createMediaStreamSource(stream);
      // Worklet has no audible output; connect to a muted gain so the graph runs.
      this.sink = ac.createGain();
      this.sink.gain.value = 0;
      this.sink.connect(ac.destination);
      this._attachWorkletNode(rate);
    }

    _attachWorkletNode(rate) {
      if (!this.ac || !this.source || !this.sink) return;
      if (this.node) {
        try { this.node.port.onmessage = null; } catch (_) {}
        try { this.source.disconnect(this.node); } catch (_) {}
        try { this.node.disconnect(); } catch (_) {}
        this.node = null;
      }
      this._captureRate = rate;
      const node = new AudioWorkletNode(this.ac, 'pcm16-downsampler', {
        processorOptions: { targetRate: rate },
      });
      node.port.onmessage = (e) => {
        const data = e && e.data;
        if (data && typeof data === 'object' && data.type === 'flushed') {
          this._onWorkletFlushed(node);
          return;
        }
        this._onPcmChunk(data);
      };
      this.source.connect(node);
      node.connect(this.sink);
      this.node = node;
    }

    _onPcmChunk(data) {
      if (this.closed || this._audioStopped || !data) return;
      let pcm;
      if (data instanceof Int16Array) {
        pcm = data;
      } else if (data.buffer instanceof ArrayBuffer) {
        pcm = new Int16Array(data.buffer, data.byteOffset || 0, Math.floor(data.byteLength / 2));
      } else if (data instanceof ArrayBuffer) {
        pcm = new Int16Array(data);
      } else {
        return;
      }
      if (pcm.length === 0) return;

      if (this._streaming) {
        if (this._targetRate && this._captureRate !== this._targetRate) {
          pcm = resamplePcm16(pcm, this._captureRate, this._targetRate);
        }
        sendPcm16Chunks(this.ws, pcm);
        return;
      }

      // Buffer PCM16 while waiting for WS open + server 'ready' (capped at 5s).
      this._preBuffer.push(pcm);
      this._preBufferBytes += pcm.byteLength;
      while (this._preBufferBytes > MAX_PREBUFFER_BYTES && this._preBuffer.length > 0) {
        const dropped = this._preBuffer.shift();
        this._preBufferBytes -= dropped.byteLength;
      }
    }

    _activateStreaming(ws, serverRate) {
      const chunks = this._preBuffer;
      const fromRate = this._captureRate;
      this._preBuffer = [];
      this._preBufferBytes = 0;

      // Switch live worklet node if server requires a non-16kHz rate (e.g. OpenAI 24kHz).
      if (!this._audioStopped && !this._stopRequested && fromRate !== serverRate) {
        this._attachWorkletNode(serverRate);
      }

      if (chunks.length > 0 && ws.readyState === WebSocket.OPEN) {
        let merged = concatPcm16(chunks);
        if (fromRate !== serverRate) {
          merged = resamplePcm16(merged, fromRate, serverRate);
        }
        sendPcm16Chunks(ws, merged);
      }

      if (this._stopPending) {
        this._stopPending = false;
        this._streaming = false;
        if (ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ type: 'stop' }));
        }
      } else if (!this._audioStopped) {
        this._streaming = true;
      }
    }

    stop() {
      if (this.closed || this._stopRequested) return;
      this._stopRequested = true;
      // Stop the mic immediately so no further audio enters the worklet.
      this._stopMicInput();
      // Flush any buffered (<80ms) tail samples from the worklet before sending
      // { type: 'stop' } to the server.
      const node = this.node;
      if (node && node.port && typeof node.port.postMessage === 'function') {
        this._flushingStop = true;
        this._flushTimer = setTimeout(() => this._completeStopAfterFlush(), WORKLET_FLUSH_TIMEOUT_MS);
        try {
          node.port.postMessage({ type: 'flush' });
          return;
        } catch (_) {
          // Fall through to immediate completion if port messaging fails.
        }
      }
      this._completeStopAfterFlush();
    }

    _onWorkletFlushed(node) {
      if (this._flushingStop && node === this.node) {
        this._completeStopAfterFlush();
      }
    }

    _completeStopAfterFlush() {
      this._clearFlushTimer();
      this._stopAudio();
      if (this.closed) return;
      if (this._streaming) {
        this._streaming = false;
        if (this.ws && this.ws.readyState === WebSocket.OPEN) {
          this.ws.send(JSON.stringify({ type: 'stop' }));
        }
      } else {
        this._stopPending = true;
      }
    }

    abort() {
      this._teardown(true);
    }

    _acquireAudioRef() {
      if (!this._audioRefHeld) {
        this._audioRefHeld = true;
        _activeCaptures++;
        cancelAcIdleSuspend();
      }
    }

    _releaseAudioRef() {
      if (this._audioRefHeld) {
        this._audioRefHeld = false;
        _activeCaptures = Math.max(0, _activeCaptures - 1);
        scheduleAcIdleSuspend();
      }
    }

    _stopMicInput() {
      try { if (this.source) this.source.disconnect(); } catch (_) {}
      try { if (this.stream) this.stream.getTracks().forEach(t => t.stop()); } catch (_) {}
      this.source = null;
      this.stream = null;
    }

    _clearFlushTimer() {
      if (this._flushTimer) {
        clearTimeout(this._flushTimer);
        this._flushTimer = null;
      }
      this._flushingStop = false;
    }

    _stopAudio() {
      this._audioStopped = true;
      this._clearFlushTimer();
      try { if (this.node && this.node.port) this.node.port.onmessage = null; } catch (_) {}
      this._stopMicInput();
      try { if (this.node) this.node.disconnect(); } catch (_) {}
      try { if (this.sink) this.sink.disconnect(); } catch (_) {}
      this.node = this.sink = this.ac = null;
      this._releaseAudioRef();
    }

    _finish(reusable) {
      if (this.closed) return;
      this.closed = true;
      this._streaming = false;
      this._stopPending = false;
      this._preBuffer = [];
      this._preBufferBytes = 0;
      const resolveAbort = this._abortResolve;
      this._abortResolve = null;
      this._stopAudio();

      const ws = this.ws;
      this.ws = null;
      if (ws) {
        clearWsHandlers(ws);
        if (reusable && ws.readyState === WebSocket.OPEN) {
          releaseIdleWs(this._poolKey, ws);
        } else {
          try { if (ws.readyState <= WebSocket.OPEN) ws.close(); } catch (_) {}
        }
      }
      if (resolveAbort) resolveAbort();
    }

    _teardown(sendCancel) {
      if (this.closed) return;
      this.closed = true;
      this._streaming = false;
      this._stopPending = false;
      this._preBuffer = [];
      this._preBufferBytes = 0;
      const resolveAbort = this._abortResolve;
      this._abortResolve = null;
      this._stopAudio();

      const ws = this.ws;
      this.ws = null;
      if (ws) {
        clearWsHandlers(ws);
        if (sendCancel && ws.readyState === WebSocket.OPEN) {
          try { ws.send(JSON.stringify({ type: 'cancel' })); } catch (_) {}
        }
        try { if (ws.readyState <= WebSocket.OPEN) ws.close(); } catch (_) {}
      }
      if (resolveAbort) resolveAbort();
    }
  }

  window.VoiceStream = VoiceStream;
})();
