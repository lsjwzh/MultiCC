(function (global) {
  'use strict';

  const deviceId = 'web-' + Math.random().toString(36).slice(2, 8);
  const state = {
    ws: null,
    stream: null,
    audio: null,
    playCtx: null,
    nextPlayTime: 0,
    activeSources: [],
    aiSpeaking: false,
    activeGenId: 0,
    cutGenId: -1,
    source: null,
    worklet: null,
    seq: 0,
    gen: 0,
    reuseId: null,
    confirmId: null,
    ready: null,
    ptsTimer: null,
  };

  const $ = id => document.getElementById(id);
  const api = (path, options) =>
    fetch(path, { credentials: 'same-origin', ...options }).then(r => r.json());
  const send = payload => {
    if (state.ws && state.ws.readyState === WebSocket.OPEN) {
      state.ws.send(JSON.stringify(payload));
    }
  };

  const capsule = document.createElement('div');
  capsule.id = 'skydive-capsule';
  capsule.hidden = true;
  capsule.innerHTML =
    '<div class="skydive-row">' +
      '<i class="skydive-dot"></i>' +
      '<strong class="skydive-title">Skydive 实时共驾</strong>' +
      '<button class="skydive-button" data-action="settings">配置</button>' +
      '<button class="skydive-button" data-action="close">收起</button>' +
    '</div>' +
    '<div class="skydive-subtitle">待命</div>' +
    '<div class="skydive-meter"><i></i></div>' +
    '<div id="skydive-confirm-box" hidden>' +
      '<div class="skydive-confirm-text"></div>' +
      '<div class="skydive-actions">' +
        '<button class="skydive-button primary" data-action="confirm-yes">确认执行</button>' +
        '<button class="skydive-button danger" data-action="confirm-no">取消</button>' +
      '</div>' +
    '</div>' +
    '<form class="skydive-cmd">' +
      '<input data-cmd placeholder="直接说，或输入指令（如：点击 文件传输助手）">' +
      '<button type="submit" class="skydive-button">执行</button>' +
    '</form>' +
    '<div class="skydive-actions">' +
      '<button class="skydive-button primary" data-action="start">开始共驾</button>' +
      '<button class="skydive-button danger" data-action="stop">停止</button>' +
    '</div>';

  document.addEventListener('DOMContentLoaded', () => {
    document.body.appendChild(capsule);
  });

  function setStatus(text, live) {
    const subtitle = capsule.querySelector('.skydive-subtitle');
    if (subtitle) subtitle.textContent = text;
    const dot = capsule.querySelector('.skydive-dot');
    if (dot) dot.classList.toggle('live', !!live);
  }

  function setMeter(level) {
    const bar = capsule.querySelector('.skydive-meter i');
    if (bar) bar.style.width = `${Math.min(100, Math.round(level * 260))}%`;
  }

  function stopPlayback() {
    while (state.activeSources.length) {
      const src = state.activeSources.pop();
      try { src.stop(); } catch (_) {}
    }
    state.nextPlayTime = 0;
    state.aiSpeaking = false;
  }

  function playDownlinkFrame(arrayBuffer) {
    const bytes = new Uint8Array(arrayBuffer);
    if (bytes.byteLength < 8) return;
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const kind = bytes[0];
    const codec = bytes[1];
    const genId = view.getUint16(2, false);
    if (kind !== 2 || codec !== 2 || genId <= state.cutGenId) return;

    const pcmBytes = bytes.subarray(8);
    const sampleCount = pcmBytes.byteLength >> 1;
    if (sampleCount <= 0) return;
    if (!state.playCtx) {
      const Ctx = global.AudioContext || global.webkitAudioContext;
      if (!Ctx) return;
      state.playCtx = new Ctx({ sampleRate: 24000 });
    }
    if (state.playCtx.state === 'suspended') {
      state.playCtx.resume().catch(() => {});
    }
    const audioBuf = state.playCtx.createBuffer(1, sampleCount, 24000);
    const channel = audioBuf.getChannelData(0);
    const pcmView = new DataView(pcmBytes.buffer, pcmBytes.byteOffset, pcmBytes.byteLength);
    for (let i = 0; i < sampleCount; i += 1) {
      channel[i] = pcmView.getInt16(i * 2, true) / 32768;
    }
    const src = state.playCtx.createBufferSource();
    src.buffer = audioBuf;
    src.connect(state.playCtx.destination);
    const startAt = Math.max(state.playCtx.currentTime + 0.015, state.nextPlayTime);
    state.nextPlayTime = startAt + audioBuf.duration;
    state.activeSources.push(src);
    state.aiSpeaking = true;
    src.onended = () => {
      const idx = state.activeSources.indexOf(src);
      if (idx >= 0) state.activeSources.splice(idx, 1);
      if (!state.activeSources.length) state.aiSpeaking = false;
    };
    src.start(startAt);
  }

  function showConfirm(data) {
    state.confirmId = data.confirmId || null;
    const box = capsule.querySelector('#skydive-confirm-box');
    if (!box) return;
    box.querySelector('.skydive-confirm-text').textContent =
      `高危操作确认：${data.label || '请确认是否执行'}`;
    box.hidden = false;
  }

  function hideConfirm() {
    state.confirmId = null;
    const box = capsule.querySelector('#skydive-confirm-box');
    if (box) box.hidden = true;
  }

  function collectSecrets(node) {
    const provider = node.querySelector('[data-provider]').value;
    const key = (node.querySelector('[data-key]').value || '').trim();
    const appId = (node.querySelector('[data-app-id]').value || '').trim();
    const secrets = {};
    if (provider === 'dashscope' && key) secrets.dashscopeApiKey = key;
    if (provider === 'volcengine') {
      if (appId) secrets.volcAppId = appId;
      if (key) secrets.volcAccessKey = key;
    }
    return Object.keys(secrets).length ? secrets : undefined;
  }

  function wizard() {
    let node = $('skydive-wizard');
    if (node) {
      node.hidden = false;
    } else {
      node = document.createElement('div');
      node.id = 'skydive-wizard';
      node.innerHTML =
        '<section class="skydive-panel">' +
          '<div class="skydive-row"><h2>Skydive 首次配置引导</h2><button class="skydive-button" data-close>关闭</button></div>' +
          '<div class="skydive-step">' +
            '<b>1. 本机桌面权限与引擎</b>' +
            '<div class="skydive-status" data-agent>正在检查 MultiCC Agent…</div>' +
          '</div>' +
          '<div class="skydive-step">' +
            '<b>2. 实时语音与定位密钥</b>' +
            '<div data-reuse-wrap hidden style="margin:8px 0">' +
              '<button class="skydive-button" data-reuse></button>' +
            '</div>' +
            '<label>实时服务商</label>' +
            '<select data-provider>' +
              '<option value="dashscope">阿里百炼千问 Omni（推荐 · 一钥全通）</option>' +
              '<option value="volcengine">火山引擎豆包 Seed-Realtime</option>' +
            '</select>' +
            '<label>模型名称</label>' +
            '<input data-model value="qwen3-omni-flash-realtime">' +
            '<div data-volc-wrap hidden>' +
              '<label>火山 App ID</label>' +
              '<input data-app-id placeholder="输入火山实时语音 App ID">' +
            '</div>' +
            '<label data-key-label>百炼 DashScope API Key</label>' +
            '<input type="password" data-key placeholder="加密存入 FileVault 保险箱，前端不留明文">' +
            '<div class="skydive-actions" style="margin-top:10px">' +
              '<button class="skydive-button primary" data-probe>保存并试连探测</button>' +
            '</div>' +
            '<div class="skydive-status" data-probe-status></div>' +
          '</div>' +
          '<div class="skydive-step">' +
            '<b>3. 安全与省钱护栏</b>' +
            '<div class="skydive-status">默认 45 秒静默自动休眠断流；删除/支付等高危操作弹出橙框二次确认；远控触屏/键鼠随时毫秒级抢占。</div>' +
            '<button class="skydive-button primary" data-start style="width:100%">开始语音共驾</button>' +
          '</div>' +
        '</section>';
      document.body.appendChild(node);

      const providerEl = node.querySelector('[data-provider]');
      providerEl.onchange = () => {
        const volc = providerEl.value === 'volcengine';
        node.querySelector('[data-volc-wrap]').hidden = !volc;
        node.querySelector('[data-key-label]').textContent =
          volc ? '火山 Access Key' : '百炼 DashScope API Key';
      };

      node.querySelector('[data-close]').onclick = () => { node.hidden = true; };
      node.querySelector('[data-reuse]').onclick = () => {
        const creds = (state.ready && state.ready.reusableCredentials) || [];
        if (!creds.length) return;
        state.reuseId = creds[0].id;
        providerEl.value = creds[0].provider || 'dashscope';
        providerEl.onchange();
        node.querySelector('[data-reuse]').textContent = `✓ 已选复用：${creds[0].label}`;
      };
      node.querySelector('[data-probe]').onclick = async () => {
        const provider = providerEl.value;
        const model = node.querySelector('[data-model]').value.trim();
        const secrets = collectSecrets(node);
        const statusEl = node.querySelector('[data-probe-status]');
        statusEl.textContent = '正在握手探测…';
        statusEl.className = 'skydive-status';
        const saved = await api('/api/skydive/config', {
          method: 'PUT',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({
            omniProvider: provider,
            omniModel: model,
            secrets,
            reuseCredentialId: state.reuseId || undefined,
          }),
        });
        const probe = await api('/api/skydive/probe', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({
            omniProvider: provider,
            omniModel: model,
            secrets,
            reuseCredentialId: state.reuseId || undefined,
          }),
        });
        statusEl.textContent = probe.ok
          ? `✓ 连接成功（${probe.latencyMs || '-'}ms）`
          : (probe.message || saved.error || '连接失败');
        statusEl.className = 'skydive-status ' + (probe.ok ? 'skydive-check' : 'skydive-error');
      };
      node.querySelector('[data-start]').onclick = () => {
        node.hidden = true;
        start();
      };
    }

    api('/api/skydive/readiness')
      .then(data => {
        state.ready = data;
        const agentEl = node.querySelector('[data-agent]');
        agentEl.textContent = data.ready
          ? '✓ MultiCC Agent 权限与模型密钥均已就绪'
          : `待完成项：${(data.missing || []).join('、')}`;
        agentEl.className = 'skydive-status ' + (data.ready ? 'skydive-check' : 'skydive-error');
        const creds = data.reusableCredentials || [];
        const reuseWrap = node.querySelector('[data-reuse-wrap]');
        if (creds.length) {
          reuseWrap.hidden = false;
          node.querySelector('[data-reuse]').textContent =
            `✨ 检测到已有密钥（${creds[0].label}），一键复用`;
        }
      })
      .catch(() => {
        node.querySelector('[data-agent]').textContent = '无法读取网关就绪状态';
      });
  }

  function connect() {
    if (state.ws && state.ws.readyState === WebSocket.OPEN) {
      return Promise.resolve();
    }
    if (state.ws) {
      try { state.ws.close(); } catch (_) {}
    }
    return new Promise((resolve, reject) => {
      const scheme = location.protocol === 'https:' ? 'wss:' : 'ws:';
      const ws = new WebSocket(`${scheme}//${location.host}/ws/skydive`);
      ws.binaryType = 'arraybuffer';
      state.ws = ws;
      let settled = false;

      ws.onopen = () => {
        settled = true;
        setStatus('已连接网关…', true);
        resolve();
      };
      ws.onclose = () => {
        setStatus('已断开', false);
        stopAudio();
        stopPlayback();
        if (!settled) {
          settled = true;
          reject(new Error('WebSocket 连接已关闭'));
        }
      };
      ws.onerror = () => {
        setStatus('连接失败', false);
        if (!settled) {
          settled = true;
          reject(new Error('WebSocket 握手失败'));
        }
      };
      ws.onmessage = event => {
        if (event.data instanceof ArrayBuffer) {
          playDownlinkFrame(event.data);
          return;
        }
        if (typeof event.data !== 'string') return;
        let frame;
        try { frame = JSON.parse(event.data); } catch { return; }
        const data = frame.data || frame;
        switch (frame.t) {
          case 'session.state':
            setStatus(
              data.state === 'active' ? '实时共驾监听中' : (data.message || data.state),
              data.state === 'active'
            );
            break;
          case 'reply.start':
            state.activeGenId = Number(data.genId || 0);
            state.cutGenId = -1;
            break;
          case 'reply.done':
            state.aiSpeaking = false;
            break;
          case 'transcript.user':
            setStatus(`你：${data.text || ''}`, true);
            break;
          case 'transcript.assistant':
            setStatus(data.text || '助手回复中…', true);
            break;
          case 'action.preview':
            setStatus(`准备执行 [${data.tier || 'cua'}]：${data.summary || ''}`, true);
            break;
          case 'action.confirm_required':
            showConfirm(data);
            break;
          case 'action.result':
            hideConfirm();
            setStatus(data.summary || (data.ok ? '执行完成' : '执行未完成'), true);
            break;
          case 'control.yielded':
            setStatus('真人远控已接管鼠标键盘', false);
            break;
          case 'mic.revoked':
            stopAudio();
            setStatus(`麦克风已切换至 ${data.by || '其他设备'}`, false);
            break;
          case 'backend.notice':
            if (data.summary || data.title) {
              setStatus(`后台任务：${data.title || ''} ${data.summary || ''}`.trim(), true);
            }
            break;
        }
      };
    });
  }

  function pcmFrame(buffer) {
    const bytes = new Uint8Array(buffer);
    const out = new Uint8Array(8 + bytes.length);
    const view = new DataView(out.buffer);
    out[0] = 1;
    out[1] = 1;
    view.setUint16(2, state.gen, false);
    view.setUint32(4, state.seq++, false);
    out.set(bytes, 8);
    return out;
  }

  function computeRms(buffer) {
    const pcm = new Int16Array(buffer);
    if (!pcm.length) return 0;
    let sum = 0;
    for (let i = 0; i < pcm.length; i += 1) {
      const s = pcm[i] / 32768;
      sum += s * s;
    }
    return Math.sqrt(sum / pcm.length);
  }

  async function startAudio() {
    stopAudio();
    state.stream = await navigator.mediaDevices.getUserMedia({
      audio: { channelCount: 1, sampleRate: 16000, echoCancellation: true, noiseSuppression: true },
    });
    state.audio = new AudioContext({ sampleRate: 16000 });
    await state.audio.audioWorklet.addModule('/skydive-worklet.js');
    state.source = state.audio.createMediaStreamSource(state.stream);
    state.worklet = new AudioWorkletNode(state.audio, 'skydive-capture');
    let speechFrames = 0;
    state.worklet.port.onmessage = event => {
      const rms = computeRms(event.data);
      setMeter(rms);
      if (rms > 0.025) {
        speechFrames += 1;
        if (state.aiSpeaking && speechFrames >= 3) {
          state.cutGenId = state.activeGenId;
          stopPlayback();
          send({ t: 'barge_in', cutGenId: state.activeGenId });
        }
      } else {
        speechFrames = 0;
      }
      if (state.ws && state.ws.readyState === WebSocket.OPEN) {
        state.ws.send(pcmFrame(event.data));
      }
    };
    state.source.connect(state.worklet);
    if (!state.ptsTimer) {
      state.ptsTimer = setInterval(() => {
        if (global.__multiccLastRenderedPtsUs) {
          send({ t: 'pts.heartbeat', viewedPtsUs: global.__multiccLastRenderedPtsUs });
        }
      }, 1000);
    }
  }

  function stopAudio() {
    if (state.ptsTimer) {
      clearInterval(state.ptsTimer);
      state.ptsTimer = null;
    }
    if (state.stream) state.stream.getTracks().forEach(track => track.stop());
    if (state.audio) state.audio.close().catch(() => {});
    state.stream = state.audio = state.source = state.worklet = null;
    setMeter(0);
  }

  async function start() {
    capsule.hidden = false;
    try {
      const ready = await api('/api/skydive/readiness');
      state.ready = ready;
      if ((ready.missing || []).includes('api_key')) {
        wizard();
        return;
      }
    } catch (_) {}
    try {
      await connect();
      send({
        t: 'mic.acquire',
        deviceId,
        clientKind: 'web',
        remoteViewing: !!global.__multiccLastRenderedPtsUs,
        viewedPtsUs: global.__multiccLastRenderedPtsUs || undefined,
      });
      await startAudio();
    } catch (error) {
      setStatus(`未能开启麦克风（仍可输入文字指令）：${error.message}`, false);
    }
  }

  function stop() {
    hideConfirm();
    send({ t: 'mic.release', deviceId });
    if (state.ws) state.ws.close();
    state.ws = null;
    stopAudio();
    stopPlayback();
    capsule.hidden = true;
  }

  async function sendText(text) {
    const clean = String(text || '').trim();
    if (!clean) return;
    capsule.hidden = false;
    await connect();
    send({
      t: 'text.input',
      text: clean,
      viewedPtsUs: global.__multiccLastRenderedPtsUs || undefined,
    });
  }

  capsule.addEventListener('submit', event => {
    event.preventDefault();
    const input = capsule.querySelector('[data-cmd]');
    if (!input || !input.value.trim()) return;
    const text = input.value.trim();
    input.value = '';
    sendText(text).catch(err => setStatus(`发送失败：${err.message}`, false));
  });

  capsule.addEventListener('click', event => {
    const action = event.target.dataset.action;
    if (action === 'settings') wizard();
    if (action === 'start') start();
    if (action === 'stop') stop();
    if (action === 'close') capsule.hidden = true;
    if (action === 'confirm-yes' && state.confirmId) {
      send({ t: 'action.confirm', confirmId: state.confirmId });
      hideConfirm();
    }
    if (action === 'confirm-no' && state.confirmId) {
      send({ t: 'action.abort', confirmId: state.confirmId });
      hideConfirm();
    }
  });

  global.MultiCCSkydive = {
    open: () => { capsule.hidden = false; },
    start,
    stop,
    openSettings: wizard,
    sendText,
  };
})(window);
