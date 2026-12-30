'use strict';

// Air 原生「语音设置」面板 —— 旧 manage 页 voice 那一格（原生 DOM，不再嵌旧 manage 页）。
//
// 这一格是四块拼出来的，来源不同、i18n 规矩也不同：
//   ① 全局实时语音 Gateway 那一块**直接复用**旧页的 manage-qwen-audio.js：它本来就是纯
//      id 驱动的（读 #qwen-audio-key 那几个输入框、往 #qwen-audio-global 里画一行状态），
//      所以这里只要按同一批 id 把输入框画出来，渲染完调一次 initialize()，之后每次
//      refresh() 再调 loadPanel()。它的文案是硬编码中文 —— 同一份模块还挂在旧页上，
//      不能为 Air 改词，所以这一块不参与 t()。
//   ② 精修（OpenRouter）、③ Whisper STT、④ 流式 ASR：旧页的实现在 manage.js 里，函数
//      绑死在旧页的 DOM 上（全局弹窗、id 查找），搬不过来，这里按原字段重写。t() 只覆盖
//      这三块（含我自己画的卡片抬头）。
//
// 密钥栏三条规矩跟旧页一致，也是最容易写错的一条：
//   · 列表接口回来的是打码值，只配当「有没有」的证据，永远不写进 value；
//   · value 一律留空，把「已配置（留空不修改）」写进 placeholder；
//   · 提交时只带有值的字段 —— 打码值绝不会被当明文回传。
(function initAirVoice(root) {
  if (!root || !root.document) return;
  const document = root.document;
  const el = id => document.getElementById(id);
  const make = (tag, text, className) => {
    const value = document.createElement(tag);
    if (text != null) value.textContent = text;
    if (className) value.className = className;
    return value;
  };
  const trim = id => (el(id)?.value || '').trim();

  // 四家流式 ASR 的 provider id：选项顺序、徽标顺序、摘要里点名的顺序都是这一份。
  const ASR_PROVIDERS = ['codex', 'openai', 'volcano', 'funasr'];

  // Codex 账号 ref 有三种合法形态：本机 CLI 登录（"global"）、16 位小写 hex
  // 官方账号 id，或 "provider:<providerId>"（任何 Codex 线路：自定义 / 借道）。
  const CODEX_ACCOUNT_ID_RE = /^[0-9a-f]{16}$/;
  const CODEX_PROVIDER_REF_PREFIX = 'provider:';
  const CODEX_PROVIDER_ID_RE = /^[A-Za-z0-9._:@+~=-]{1,128}$/;
  function isCodexAccountId(value) {
    return value === 'global' || CODEX_ACCOUNT_ID_RE.test(value);
  }
  function isCodexProviderRef(value) {
    if (typeof value !== 'string' || !value.startsWith(CODEX_PROVIDER_REF_PREFIX)) return false;
    const id = value.slice(CODEX_PROVIDER_REF_PREFIX.length);
    return CODEX_PROVIDER_ID_RE.test(id) && !id.startsWith('.') && !id.includes('..');
  }
  function isCodexAccountRef(value) {
    return isCodexAccountId(value) || isCodexProviderRef(value);
  }
  function isBorrowedCodexProvider(provider) {
    return typeof provider?.baseUrl === 'string' && /\/codex-proxy\/[^/]+/.test(provider.baseUrl);
  }

  let context = null;
  // 默认显示当前引擎的配置。
  // 状态放在模块上而不是 DOM 上 —— 面板重开时用户上次展开过的那一版还在。
  let asrOpen = true;

  const style = document.createElement('style');
  style.textContent = `
.air-voice { display: grid; gap: 14px; min-width: 0; }
.air-voice-card { min-width: 0; }
.air-voice-facts { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(195px, 100%), 1fr)); gap: 12px; margin: 14px 0 8px; }
.air-voice-facts > div { display: grid; align-content: start; gap: 4px; min-width: 0; }
.air-voice-facts span { color: var(--muted); font-size: 12px; }
.air-voice-facts strong { font-size: 13px; overflow-wrap: anywhere; }
.air-voice [hidden] { display: none !important; }
.air-voice details > summary { cursor: pointer; padding: 10px 0; color: var(--text); font-weight: 600; }
.air-voice .air-voice-desc, .air-voice .air-voice-summary { font-size: 13px; }
.air-voice .air-voice-summary { padding: 10px 12px; border-radius: 8px; background: var(--hairline); }
.air-voice-desc { margin: 0; color: var(--muted); font-size: 11px; line-height: 1.6; }
/* 旧页那种「左标签右控件」的一行。窄屏上标签先落一行，控件不再被挤成一条缝。 */
.air-voice-row { display: grid; grid-template-columns: 132px minmax(0, 1fr); align-items: center; gap: 8px 10px; margin-top: 10px; }
.air-voice-row > label { color: var(--muted); font-size: 11px; }
.air-voice-cell { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; min-width: 0; }
.air-voice-cell > input, .air-voice-cell > select { flex: 1 1 220px; min-width: 0; }
.air-voice-inline { display: flex; flex: 1 1 220px; align-items: center; gap: 8px; min-width: 0; }
.air-voice-inline > input { flex: 0 1 120px; }
.air-voice-hint { color: var(--faint); font-size: 10.5px; line-height: 1.5; }
.air-voice-hint-block { margin: 6px 0 0 142px; }
.air-voice-save { display: flex; align-items: center; flex-wrap: wrap; gap: 10px; margin-top: 14px; }
.air-voice-save > button { width: auto; }
.air-voice-global-call { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; margin-top: 12px; }
.air-voice-global-call > button { width: auto; }
.air-voice-global-call .air-voice-desc { margin: 0; }
.air-voice-beta-tag { font-size: 11px; letter-spacing: .06em; padding: 1px 6px; border-radius: 999px;
  border: 1px solid var(--border); color: var(--muted); }
.air-voice-status { color: var(--muted); font-size: 10.5px; }
.air-voice-status.ok { color: #2c7d5c; }
.air-voice-status.err { color: #b34b34; }
.air-voice-summary { margin: 8px 0 0; font-size: 11px; line-height: 1.5; }
.air-voice-toggle { width: auto; min-height: 30px; padding: 4px 8px; color: #537493; border-color: transparent; background: transparent; font-size: 10px; }
.air-voice-group { padding-top: 12px; margin-top: 12px; border-top: 1px solid var(--hairline); }
.air-voice-group:first-child { padding-top: 0; margin-top: 0; border-top: 0; }
.air-voice-group-head { display: flex; align-items: center; gap: 8px; margin-bottom: 2px; }
.air-voice-group-head strong { color: var(--text); font-size: 12.5px; }
.air-voice-badge { color: var(--faint); font-size: 10.5px; }
.air-voice-error { margin: 0; }
.air-voice-asr-body { margin-top: 4px; }
.air-voice-asr-body[hidden] { display: none; }
/* 本地模型下载条。宽度就是「已下载/总量」，没有百分比文字也一样能读。 */
.air-voice-bar { height: 6px; margin: 8px 0 0; border-radius: 999px; background: var(--hairline); overflow: hidden; }
.air-voice-bar[hidden] { display: none; }
.air-voice-bar-fill { height: 100%; width: 0; border-radius: 999px; background: var(--accent); transition: width .3s ease; }
.air-voice-bar-fill.err { background: #b34b34; }
.air-voice-models { display: grid; gap: 8px; margin-top: 10px; }
.air-voice-model-item { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 8px 12px;
  padding: 9px 11px; border-radius: 8px; border: 1px solid var(--hairline); background: var(--surface, transparent); }
.air-voice-model-item.active { border-color: var(--accent); }
.air-voice-model-info { flex: 1 1 240px; min-width: 0; }
.air-voice-model-head { display: flex; align-items: center; flex-wrap: wrap; gap: 6px; font-size: 12px; color: var(--text); }
.air-voice-model-tag { font-size: 10px; padding: 1px 6px; border-radius: 999px; border: 1px solid var(--border); color: var(--muted); }
.air-voice-model-tag.active { border-color: var(--accent); color: var(--accent); }
.air-voice-model-meta { margin: 2px 0 0; font-size: 10.5px; color: var(--muted); line-height: 1.45; }
.air-voice-model-actions { display: flex; align-items: center; gap: 8px; }
.air-voice-model-actions > button { width: auto; min-height: 28px; padding: 4px 10px; font-size: 11px; }
/* 语音输入还用不了时顶在面板最上面的那条：说清缺什么、给一颗能直接动手的按钮。 */
.air-voice-setup { display: flex; align-items: center; flex-wrap: wrap; gap: 8px 12px; padding: 12px 14px; border-radius: 10px;
  border: 1px solid var(--accent); background: color-mix(in srgb, var(--accent) 8%, transparent); }
.air-voice-setup[hidden] { display: none; }
.air-voice-setup p { flex: 1 1 260px; margin: 0; font-size: 12px; line-height: 1.6; }
.air-voice-setup button { width: auto; }
@media (max-width: 620px) {
  .air-voice-row { grid-template-columns: 1fr; }
  .air-voice-hint-block { margin-left: 0; }
}`;

  function button(text, handler, className = '') {
    const node = make('button', text, className);
    node.type = 'button';
    node.onclick = handler;
    return node;
  }

  // 左标签右控件的一行。controls 是把控件塞进第二格的内容（多数时候就一个 input）。
  function row(labelText, ...controls) {
    const line = make('div', null, 'air-voice-row');
    line.append(make('label', labelText));
    const cell = make('div', null, 'air-voice-cell');
    cell.append(...controls.filter(Boolean));
    line.append(cell);
    return line;
  }

  function input(id, type = 'text', placeholder = null) {
    const node = make('input');
    node.id = id;
    node.type = type;
    node.autocomplete = 'off';
    node.spellcheck = false;
    if (placeholder) node.placeholder = placeholder;
    return node;
  }

  // 密钥栏：打码值不进 value，只当「是否已配置」用。
  function keyInput(id, placeholder) {
    const node = input(id, 'password', placeholder);
    node.autocomplete = 'new-password';
    return node;
  }

  // 卡片外壳：抬头（eyebrow + 标题，右边可以挂一个动作）+ 正文。抬头由这里一次装好，
  // 调用方只负责往返回的节点上追加正文 —— 「忘了把抬头拼进 DOM」这种事就无从发生。
  function card(eyebrow, title, extra = null) {
    const section = make('section', null, 'admin-panel air-voice-card');
    const head = make('div', null, 'admin-panel-head');
    const titleBox = make('div');
    titleBox.append(make('span', eyebrow, 'eyebrow'), make('h3', title));
    head.append(titleBox);
    if (extra) head.append(extra);
    section.append(head);
    return section;
  }

  function optionalCard(id, title) {
    const details = make('details', null, 'admin-panel air-voice-card');
    details.id = id;
    details.append(make('summary', title));
    return details;
  }

  function setStatus(nodes, text, tone) {
    for (const node of nodes) {
      if (!node) continue;
      node.textContent = text;
      node.className = `air-voice-status${tone ? ' ' + tone : ''}`;
    }
  }

  const TTS_NAMES = { edge: 'Edge TTS', openai: 'OpenAI', volcano: 'Volcano' };

  function ttsCard() {
    const section = card('TTS', t('voiceTtsTitle'));
    const fields = make('div');
    fields.id = 'voice-tts-fields';
    const select = make('select');
    select.id = 'voice-tts-provider';
    const state = make('p', '', 'air-voice-desc');
    state.id = 'voice-tts-state';
    const status = make('span', '', 'air-voice-status');
    const footer = make('div', null, 'air-voice-save');
    const save = button(t('save'), async () => {
      const tts = { provider: select.value };
      for (const field of fields.querySelectorAll('input')) {
        const value = field.value.trim();
        if (value && value !== field.defaultValue) tts[field.name] = value;
      }
      select.disabled = save.disabled = true;
      try {
        await context.api('/api/settings/voice', { tts });
        fields.replaceChildren();
        setStatus([status], t('saved'), 'ok');
        const data = await context.api('/api/settings/voice');
        paintTts(data.tts);
      } catch (err) {
        setStatus([status], t('saveFailed', { error: err.message || String(err) }), 'err');
        save.disabled = false;
      } finally { select.disabled = false; }
    }, 'primary');
    save.id = 'voice-tts-save';
    footer.append(save, status);
    section.append(make('p', t('voiceTtsDesc'), 'air-voice-desc'),
      row(t('voiceTtsEngine'), select), state, fields, footer, make('p', t('voiceEngineSaveHint'), 'air-voice-desc'));
    return section;
  }

  function paintTts(tts = {}) {
    const select = el('voice-tts-provider');
    select.replaceChildren(...Object.entries(TTS_NAMES).map(([id, label]) => {
      const option = make('option', id === 'volcano' ? t('airVoiceAsrNameVolcano') : label);
      option.value = id;
      return option;
    }));
    select.value = tts.provider || 'edge';
    select.onchange = () => {
      const id = select.value;
      const state = tts.status?.[id];
      el('voice-tts-state').textContent = [
        state?.ready ? t('voiceEngineReady') : t('voiceNotReady'),
        state?.reason,
      ].filter(Boolean).join(' · ');
      const fields = el('voice-tts-fields');
      fields.replaceChildren();
      const voice = input('voice-tts-voice');
      voice.name = id + 'Voice';
      voice.defaultValue = tts[voice.name] || '';
      fields.append(row(t('voiceTtsVoice'), voice));
      const missing = [];
      function credential(key, label, present) {
        const node = keyInput('voice-tts-' + key, present ? t('airVoiceKeyConfiguredHint') : label);
        node.name = key;
        if (!present) missing.push(node);
        fields.append(row(label, node));
      }
      if (id === 'openai') {
        credential('openaiApiKey', t('airVoiceFieldApiKey'), state?.ready || tts.hasOpenaiKey);
      } else if (id === 'volcano') {
        credential('volcanoAppId', t('airVoiceFieldAppId'), state?.ready || tts.hasVolcanoAppId);
        credential('volcanoToken', t('airVoiceFieldAccessToken'), state?.ready || tts.hasVolcanoToken);
      }
      fields.oninput = () => {
        el('voice-tts-save').disabled = !id || (id === 'edge' && !state?.ready)
          || missing.some(node => !node.value.trim());
      };
      fields.oninput();
    };
    select.onchange();
  }

  // ── ① 全局实时语音 Gateway（复用 manage-qwen-audio.js）──────────────────
  // 这几个 id 是那份模块的接口，不是我的排版选择：它按 id 读写，认不得别的名字。
  // 三个按钮的 onclick 直接落到它挂在 window 上的函数（保存 / 安装 / 安装并启用）。
  function qwenCard() {
    const section = optionalCard('voice-call', t('airVoiceQwenTitle'));
    // 这一段是旧页那张卡的说明，跟它下面那行状态属于同一块功能；但它是**我**画在面板里的
    // 文案（不是 manage-qwen-audio.js 渲染的），所以照样走 t()。真正没走 t() 的是那份模块
    // 自己渲染的东西：#qwen-audio-global 里那一行、它的状态文字，以及安装按钮的文案
    // —— 那些字符串还挂在旧 manage 页上，不能为 Air 单独改词。
    section.append(make('p', t('airVoiceQwenDesc'), 'air-voice-desc'));
    section.append(
      row(t('airVoiceQwenKey'), keyInput('qwen-audio-key', 'sk-...')),
      row(t('airVoiceQwenUrl'), input('qwen-audio-url', 'text', 'wss://dashscope.aliyuncs.com/api-ws/v1/realtime')),
      row(t('airVoiceQwenModel'), input('qwen-audio-model', 'text', 'qwen-audio-3.0-realtime-plus')),
      row(t('airVoiceQwenVoice'), input('qwen-audio-voice', 'text', 'longanqian')),
    );
    const global = make('div', null, 'air-voice-global');
    global.id = 'qwen-audio-global';
    section.append(global);
    const status = make('span');
    status.id = 'qwen-audio-status';
    status.className = 'air-voice-status';
    // install / enable 两个 id 由那份模块读（它要改安装按钮的文案与禁用态）。
    const save = button(t('airVoiceQwenSave'), () => root.saveQwenAudioSettings?.());
    save.id = 'qwen-audio-save';
    const install = button(t('airVoiceQwenInstall'), () => root.installQwenAudioRuntime?.());
    install.id = 'qwen-audio-install';
    const enable = button(t('airVoiceQwenEnable'), () => root.enableQwenAudioGlobal?.(), 'primary');
    enable.id = 'qwen-audio-enable';
    const footer = make('div', null, 'air-voice-save');
    footer.append(save, install, enable, status);
    section.append(footer);
    // 全局实时语音的启动入口。旧 manage 页把它放在首页那颗 #overview-voice-beta
    // 按钮上；那一页和看板页都删了之后，web 上就只剩聊天页一个入口，所以这里补回来
    // —— 同一个 openGlobalVoice()，同一条 /api/v1/voice-gateway/launch，BETA 的标记
    // 照旧留着（功能确实还在 beta，别在搬家的时候把话说满）。
    const callRow = make('div', null, 'air-voice-global-call');
    const call = button(t('globalVoiceCall'), () => root.MultiCCManageQwenAudio?.openGlobalVoice(call));
    call.id = 'air-voice-global-call';
    const beta = make('span', 'BETA', 'air-voice-beta-tag');
    const hint = make('span', t('globalVoiceBetaHint'), 'air-voice-desc');
    callRow.append(call, beta, hint);
    section.append(callRow);
    return section;
  }

  // ── ④ 实时语音识别（流式 ASR）────────────────────────────────────────
  // 旧页是一个嵌套弹窗。Air 里不再叠弹窗：整块收在卡片里，抬头那行摘要说清「默认哪家 /
  // 已配置哪几家」，展开才出九栏，配置能力跟旧弹窗一样。
  function asrGroup(title, badgeId, fields) {
    const group = make('div', null, 'air-voice-group');
    const head = make('div', null, 'air-voice-group-head');
    head.append(make('strong', title));
    const badge = make('span');
    badge.id = badgeId;
    badge.className = 'air-voice-badge';
    head.append(badge);
    group.append(head, ...fields);
    return group;
  }

  // ── ④-a 本地语音模型 ─────────────────────────────────────────────────
  // 运行库、下载的模型文件和已加载的识别器是独立状态。
  let localPoll = null;
  let localLastState = '';

  // 每个 state 对应「徽标 + 说明 + 按钮」，一张表列完 —— 加状态时漏画哪一格一眼可见。
  const LOCAL_STATES = {
    ready: { badge: 'airVoiceLocalBadgeReady', desc: 'airVoiceLocalReadyDesc', action: null },
    missing: { badge: 'airVoiceLocalBadgeMissing', desc: 'airVoiceLocalMissingDesc', action: 'download' },
    downloading: { badge: 'airVoiceLocalBadgeDownloading', desc: 'airVoiceLocalDownloadingDesc', action: 'cancel' },
    failed: { badge: 'airVoiceLocalBadgeFailed', desc: 'airVoiceLocalFailedDesc', action: 'download' },
    unsupported: { badge: 'airVoiceLocalBadgeUnsupported', desc: 'airVoiceLocalUnsupportedDesc', action: null },
    disabled: { badge: 'airVoiceLocalBadgeDisabled', desc: 'airVoiceLocalDisabledDesc', action: null },
  };

  // 下载中那一行：进度 + 速度 + 剩余时间。速度与 ETA 是服务端算好的（它才知道真实速率），
  // 这里只做单位与量纲的呈现 —— 数字一律交给 shared/format.js 的 formatBytes（它已由
  // air.html 在 air-voice.js 之前加载），本文件不自己除 1024。
  function localProgressText(dl) {
    const parts = [t('airVoiceLocalProgress', {
      percent: dl.percent || 0,
      done: formatBytes(dl.doneBytes),
      total: formatBytes(dl.totalBytes),
    })];
    if (dl.bytesPerSec > 0) parts.push(t('airVoiceLocalSpeed', { value: formatBytes(dl.bytesPerSec) }));
    if (dl.etaSec > 0) {
      const m = Math.floor(dl.etaSec / 60);
      const s = dl.etaSec % 60;
      parts.push(m ? t('airVoiceLocalEtaMin', { m, s }) : t('airVoiceLocalEtaSec', { n: s }));
    }
    return parts.join(' · ');
  }

  const LOCAL_MODEL_META = {
    'sense-voice-funasr-nano': {
      name: 'airVoiceLocalModelSenseVoiceName',
      desc: 'airVoiceLocalModelSenseVoiceDesc',
    },
    'funasr-nano': {
      name: 'airVoiceLocalModelFunasrNanoName',
      desc: 'airVoiceLocalModelFunasrNanoDesc',
    },
    'fire-red-asr2': {
      name: 'airVoiceLocalModelFireRedAsr2Name',
      desc: 'airVoiceLocalModelFireRedAsr2Desc',
    },
  };

  function paintRuntime(local = {}) {
    const facts = el('voice-runtime-facts');
    const state = (value, yes, no) => value === true ? yes : value === false ? no : t('voiceUnknown');
    const model = local.activeModel || local.model;
    const name = LOCAL_MODEL_META[model]?.name;
    const library = state(local.libraryFound, local.sherpaVersion || t('voiceFound'), t('voiceMissing'));
    const entries = [
      [t('voiceRuntime'), 'sherpa-onnx · ' + library],
      [t('voiceLocalModel'), name ? t(name) : model || '—'],
      [t('voiceWeights'), state(local.modelsPresent, t('voiceInstalled'), t('voiceNotInstalled'))],
      [t('voiceLoadingState'), state(local.loaded, t('voiceLoaded'), t('voiceNotLoaded'))],
    ];
    facts.replaceChildren(...entries.map(([label, value]) => {
      const item = make('div');
      item.append(make('span', label), make('strong', value));
      return item;
    }));
    const reason = el('voice-runtime-reason');
    reason.textContent = local.reason || '';
    reason.hidden = !local.reason;
  }

  function paintLocalModels(dl, state) {
    const list = el('asr-local-models');
    if (!list) return;
    const models = Array.isArray(dl.models) ? dl.models : [];
    const blocked = state === 'unsupported' || state === 'disabled';
    list.hidden = !models.length || blocked;
    if (list.hidden) return;
    const downloadingAny = !!dl.downloadingModel || state === 'downloading';
    list.replaceChildren(...models.map((m) => {
      const meta = LOCAL_MODEL_META[m.id] || {};
      const item = make('div', null, `air-voice-model-item${m.active ? ' active' : ''}`);
      const info = make('div', null, 'air-voice-model-info');
      const head = make('div', null, 'air-voice-model-head');
      head.append(make('strong', meta.name ? t(meta.name) : m.id));
      head.append(make('span', formatBytes(m.totalBytes || 0), 'air-voice-model-tag'));
      if (m.isDefault) head.append(make('span', t('airVoiceLocalTagDefault'), 'air-voice-model-tag'));
      if (m.active && m.installed) head.append(make('span', t('airVoiceLocalTagActive'), 'air-voice-model-tag active'));
      const descText = meta.desc ? t(meta.desc) : (m.dir || '');
      const statusSuffix = m.state === 'downloading'
        ? ` · ${localProgressText(m)}`
        : m.state === 'failed'
          ? ` · ${m.error || t('airVoiceLocalUnknownError')}`
          : '';
      const metaLine = make('p', `${descText}${statusSuffix}`, 'air-voice-model-meta');
      if (m.state === 'failed') metaLine.style.color = '#b34b34';
      info.append(head, metaLine);

      const actions = make('div', null, 'air-voice-model-actions');
      if (m.state === 'downloading') {
        actions.append(button(t('airVoiceLocalCancel'), () => localModelAction('cancel', m.id)));
      } else if (m.installed) {
        if (!m.active) {
          actions.append(button(t('airVoiceLocalUseModel'), () => localModelAction('select', m.id), 'primary'));
        } else {
          actions.append(make('span', t('airVoiceLocalBadgeReady'), 'air-voice-badge'));
        }
      } else {
        const label = m.state === 'failed' ? t('airVoiceLocalRetry') : t('airVoiceLocalDownload');
        const btn = button(label, () => localModelAction('download', m.id), m.active || m.isDefault ? 'primary' : '');
        if (downloadingAny) btn.disabled = true;
        actions.append(btn);
      }
      item.append(info, actions);
      return item;
    }));
  }

  function paintLocalModel(dl) {
    if (!dl) return;
    const state = LOCAL_STATES[dl.state] ? dl.state : 'missing';
    const spec = LOCAL_STATES[state];
    const badge = el('asr-local-badge');
    if (badge) {
      badge.textContent = t(spec.badge);
      badge.style.color = state === 'ready' ? 'var(--accent)'
        : (state === 'failed' || state === 'unsupported') ? '#b34b34' : 'var(--faint)';
    }
    const desc = el('asr-local-desc');
    if (desc) {
      desc.textContent = state === 'failed'
        ? t(spec.desc, { error: dl.error || t('airVoiceLocalUnknownError') })
        : t(spec.desc);
    }
    const bar = el('asr-local-bar');
    const fill = el('asr-local-bar-fill');
    const status = el('asr-local-status');
    const action = el('asr-local-action');
    if (bar && fill) {
      bar.hidden = state !== 'downloading';
      fill.style.width = `${Math.max(0, Math.min(100, dl.percent || 0))}%`;
      fill.className = `air-voice-bar-fill${state === 'failed' ? ' err' : ''}`;
    }
    if (status) setStatus([status], state === 'downloading' ? localProgressText(dl) : '', '');
    if (action) {
      // 同一颗按钮换三种身份：下载 / 取消 / 重试。没有动作的状态（已就绪、平台不支持、
      // 已关闭）就把按钮收起来，别留一颗点了没反应的按钮。
      action.hidden = !spec.action;
      action.dataset.action = spec.action || '';
      if (spec.action) action.textContent = t(spec.action === 'cancel' ? 'airVoiceLocalCancel' : (state === 'failed' ? 'airVoiceLocalRetry' : 'airVoiceLocalDownload'));
    }
    paintLocalModels(dl, state);
    // 下载状态变了就播一条通知；轮询每次都会重画，只有真的跨过状态才说一次。
    if (state !== localLastState) {
      if (state === 'ready' && localLastState) context?.notice?.(t('airVoiceLocalReadyNotice'));
      else if (state === 'failed' && localLastState === 'downloading') context?.notice?.(t('airVoiceLocalFailedNotice'));
      localLastState = state;
    }
    if (state === 'downloading') startLocalPoll(); else stopLocalPoll();
  }

  // 面板被切走时 DOM 会被 replaceChildren 换掉，没有 destroy 钩子 —— 所以每轮先看状态节点
  // 还在不在文档里，不在就自己停。下载在服务端照跑，回来时 load() 会重新读到进度。
  async function refreshLocalModel() {
    // Polling a download must not reset the provider or unfinished credential edits.
    const data = await context.api('/api/settings/voice');
    const status = data.asr?.status || {};
    paintRuntime(status.local);
    paintLocalModel(status.local?.download);
    paintAsrSummary(data.asr || {}, status);
    paintSetup(data, status);
  }

  function startLocalPoll() {
    if (localPoll) return;
    localPoll = setInterval(async () => {
      if (!el('asr-local-status') || !document.contains(el('asr-local-status'))) { stopLocalPoll(); return; }
      try { await refreshLocalModel(); } catch (_) { /* retry next tick */ }
    }, 1500);
  }

  function stopLocalPoll() {
    if (!localPoll) return;
    clearInterval(localPoll);
    localPoll = null;
  }

  async function localModelAction(action, modelId = null) {
    const button_ = el('asr-local-action');
    if (button_) button_.disabled = true;
    try {
      const payload = modelId ? { action, model: modelId } : { action };
      const result = await context.api('/api/settings/voice/asr-model', payload);
      if (result && result.status) paintLocalModel(result.status);
      await refreshLocalModel();
      if (action === 'download') context?.notice?.(t('airVoiceLocalDownloadStarted'));
      else if (action === 'select') context?.notice?.(t('airVoiceLocalSwitchedNotice'));
      else if (result && result.cancelled) context?.notice?.(t('airVoiceLocalCancelledNotice'));
    } catch (err) {
      setStatus([el('asr-local-status')], t('airVoiceLocalActionFailed', { error: err.message || String(err) }), 'err');
    } finally {
      if (button_) button_.disabled = false;
    }
  }

  function localModelGroup() {
    const group = make('div', null, 'air-voice-group');
    const head = make('div', null, 'air-voice-group-head');
    head.append(make('strong', t('airVoiceLocalTitle')));
    const badge = make('span');
    badge.id = 'asr-local-badge';
    badge.className = 'air-voice-badge';
    head.append(badge);
    const desc = make('p', '', 'air-voice-desc');
    desc.id = 'asr-local-desc';
    const bar = make('div', null, 'air-voice-bar');
    bar.id = 'asr-local-bar';
    bar.hidden = true;
    const fill = make('div', null, 'air-voice-bar-fill');
    fill.id = 'asr-local-bar-fill';
    bar.append(fill);
    const status = make('span');
    status.id = 'asr-local-status';
    status.className = 'air-voice-status';
    // The label flips between download / cancel / retry; the click must follow it.
    const action = button(t('airVoiceLocalDownload'), () => localModelAction(action.dataset.action || 'download'), 'primary');
    action.id = 'asr-local-action';
    const footer = make('div', null, 'air-voice-save');
    footer.append(action, status);
    const models = make('div', null, 'air-voice-models');
    models.id = 'asr-local-models';
    models.hidden = true;
    group.append(head, desc, bar, footer, models);
    return group;
  }

  function asrCard() {
    const toggle = button(asrOpen ? t('airVoiceAsrCollapse') : t('airVoiceAsrExpand'), () => setAsrOpen(!asrOpen), 'air-voice-toggle');
    toggle.id = 'air-voice-asr-toggle';
    const section = card('ASR', t('airVoiceAsrTitle'), toggle);
    section.append(make('p', t('airVoiceAsrDesc'), 'air-voice-desc'));
    const summary = make('p', '', 'air-voice-summary');
    summary.id = 'asr-summary';
    const facts = make('div', null, 'air-voice-facts');
    facts.id = 'voice-runtime-facts';
    const reason = make('p', '', 'air-voice-status err');
    reason.id = 'voice-runtime-reason';
    section.append(summary, facts, reason, make('p', t('voiceRuntimeHint'), 'air-voice-desc'));

    const body = make('div', null, 'air-voice-asr-body');
    body.id = 'air-voice-asr-body';
    body.hidden = !asrOpen;
    const providerLabels = {
      auto: t('airVoiceAsrProviderAuto'),
      local: t('airVoiceLocalTitle'),
      whisper: 'Whisper',
      codex: t('airVoiceAsrProviderCodex'),
      openai: t('airVoiceAsrProviderOpenai'),
      volcano: t('airVoiceAsrProviderVolcano'),
      funasr: t('airVoiceAsrProviderFunasr'),
    };
    const select = make('select');
    select.id = 'asr-provider';
    for (const provider of ['auto', 'local', ...ASR_PROVIDERS, 'whisper']) {
      const option = make('option', providerLabels[provider]);
      option.value = provider;
      select.append(option);
    }
    select.onchange = () => showProvider(select.value);
    body.append(row(t('airVoiceAsrProviderLabel'), select));
    // Codex 账号/线路转写：官方账号 + 所有 Codex 线路（含借道），选项见 paintCodexAccounts。
    // 先垫一条「跟随当前」占位，列表还没回来或拉失败时下拉也不至于是一片空白。
    const codexSelect = make('select');
    codexSelect.id = 'asr-codex-account';
    const codexAuto = make('option', t('airVoiceAsrCodexAccountAuto'));
    codexAuto.value = '';
    codexSelect.append(codexAuto);
    const codexHint = make('div', null, 'air-voice-hint air-voice-hint-block');
    codexHint.append(make('div', t('airVoiceAsrCodexHint')));
    const codexAccountsStatus = make('span');
    codexAccountsStatus.id = 'asr-codex-accounts-status';
    codexAccountsStatus.className = 'air-voice-status';
    codexHint.append(codexAccountsStatus);
    const codexGroup = asrGroup(t('airVoiceAsrGroupCodex'), 'asr-codex-badge', [
      row(t('airVoiceAsrCodexAccountLabel'), codexSelect),
    ]);
    codexGroup.append(codexHint);
    body.append(
      codexGroup,
      asrGroup(t('airVoiceAsrGroupOpenai'), 'asr-openai-badge', [
        row(t('airVoiceFieldApiKey'), keyInput('asr-openai-key', 'sk-...')),
        row(t('airVoiceFieldEndpoint'), input('asr-openai-url', 'text', 'wss://api.openai.com/v1/realtime')),
        row(t('airVoiceFieldModel'), input('asr-openai-model', 'text', 'gpt-4o-transcribe')),
      ]),
      asrGroup(t('airVoiceAsrGroupVolcano'), 'asr-volc-badge', [
        row(t('airVoiceFieldAppId'), keyInput('asr-volc-appid', t('airVoicePhVolcAppId'))),
        row(t('airVoiceFieldAccessToken'), keyInput('asr-volc-token', t('airVoicePhVolcToken'))),
        row(t('airVoiceFieldResourceId'), input('asr-volc-resource', 'text', 'volc.bigasr.sauc.duration')),
        row(t('airVoiceFieldEndpoint'), input('asr-volc-url', 'text', 'wss://openspeech.bytedance.com/api/v3/sauc/bigmodel')),
      ]),
      asrGroup(t('airVoiceAsrGroupFunasr'), 'asr-funasr-badge', [
        row(t('airVoiceFieldWsUrl'), input('asr-funasr-url', 'text', 'ws://127.0.0.1:10095')),
        row(t('airVoiceFieldMode'), input('asr-funasr-mode', 'text', '2pass')),
      ]),
    );
    const status = make('span');
    status.id = 'asr-status';
    status.className = 'air-voice-status';
    const footer = make('div', null, 'air-voice-save');
    const save = button(t('save'), () => saveAsr(), 'primary');
    save.id = 'asr-save';
    footer.append(save, status);
    body.append(footer, make('p', t('voiceEngineSaveHint'), 'air-voice-desc'));
    const offline = make('details');
    offline.id = 'asr-offline';
    offline.append(make('summary', t('airVoiceLocalTitle')), localModelGroup());
    section.append(body, offline);
    return section;
  }

  // 兼容保留的 OpenRouter 与 Whisper 连接设置。
  function openrouterCard() {
    const section = optionalCard('voice-openrouter', t('airVoiceOpenrouterTitle'));
    section.append(
      make('p', t('airVoiceOpenrouterDesc'), 'air-voice-desc'),
      row(t('airVoiceFieldEndpoint'), input('vs-base-url', 'text', 'https://openrouter.ai/api/v1')),
      row(t('airVoiceFieldApiKey'), keyInput('vs-api-key', 'sk-or-v1-...')),
      row(t('airVoiceFieldModel'), input('vs-model', 'text', 'google/gemini-2.0-flash-001')),
    );
    const status = make('span');
    status.id = 'vs-status';
    status.className = 'air-voice-status';
    const save = button(t('save'), () => saveVoice('vs'), 'primary');
    save.id = 'vs-save';
    const footer = make('div', null, 'air-voice-save');
    footer.append(save, status);
    section.append(footer);
    return section;
  }

  function whisperCard() {
    const section = optionalCard('voice-whisper', t('airVoiceWhisperTitle'));
    section.append(
      make('p', t('airVoiceWhisperDesc'), 'air-voice-desc'),
      row(t('airVoiceFieldEndpoint'), input('ws-base-url', 'text', 'https://openrouter.ai/api/v1')),
      row(t('airVoiceFieldApiKey'), keyInput('ws-api-key', t('airVoiceWhisperKeyHint'))),
      row(t('airVoiceFieldModel'), input('ws-model', 'text', 'whisper-large-v3-turbo')),
      row(t('airVoiceFieldLanguage'), (() => {
        const inline = make('div', null, 'air-voice-inline');
        inline.append(input('ws-language', 'text', 'zh'), make('span', t('airVoiceWhisperLangHint'), 'air-voice-hint'));
        return inline;
      })()),
      row(t('airVoiceFieldPrompt'), input('ws-prompt', 'text', 'React, useState, TypeScript, Claude Code, MultiCC, SSE')),
    );
    // prompt 的说明在输入框下面两行，跟旧页一样左缩进对齐到控件那一列。
    const hint = make('div', null, 'air-voice-hint air-voice-hint-block');
    hint.append(make('div', t('airVoiceWhisperPromptHint')), make('div', t('airVoiceWhisperPromptHint2')));
    section.append(hint);
    const status = make('span');
    status.id = 'ws-status';
    status.className = 'air-voice-status';
    const save = button(t('save'), () => saveVoice('ws'), 'primary');
    save.id = 'ws-save';
    const footer = make('div', null, 'air-voice-save');
    footer.append(save, status);
    section.append(footer);
    return section;
  }

  // ── 读回与回填 ───────────────────────────────────────────────────────
  function setValue(id, value) {
    const node = el(id);
    if (node) node.value = value || '';
  }

  // 打码值只决定 placeholder：value 永远留空，回传的也只有用户新填的值。
  function setKeyHint(id, hasKey, example) {
    const node = el(id);
    if (!node) return;
    node.value = '';
    node.placeholder = hasKey ? t('airVoiceKeyConfiguredHint') : example;
  }

  function setBadge(id, ready) {
    const node = el(id);
    if (!node) return;
    node.textContent = ready ? t('airVoiceAsrReady') : t('airVoiceAsrNotConfigured');
    node.style.color = ready ? 'var(--accent)' : 'var(--faint)';
  }

  function showProvider(value) {
    for (const name of ASR_PROVIDERS) {
      const id = name === 'volcano' ? 'volc' : name;
      el(`asr-${id}-badge`).closest('.air-voice-group').hidden = name !== value;
    }
    el('asr-offline').open = value === 'local';
    el('voice-whisper').open = value === 'whisper';
  }

  function setAsrProvider(value) {
    const select = el('asr-provider');
    select.value = ['local', 'whisper', ...ASR_PROVIDERS].includes(value) ? value : 'auto';
    showProvider(select.value);
  }

  function codexAccountOption(value, label) {
    const option = make('option', label);
    option.value = value;
    return option;
  }

  // Codex 账号下拉：官方账号表由 /api/codex/accounts 现拉，所有 Codex 线路
  // （自定义 / 借道导入）由 /api/providers?appType=codex 现拉。官方账号用
  // 16 位 hex / "global"，线路用 "provider:<providerId>"。
  // accounts 为 null 表示这次没拉到列表：保留已有选项，只保证配置值仍能被选中，
  // 同时把失败提示挂到 hint 下面 —— 绝不抛出，别把整块面板连累成加载失败。
  function paintCodexAccounts(accounts, configured) {
    const select = el('asr-codex-account');
    if (!select) return;
    const wanted = typeof configured === 'string' ? configured.trim() : '';
    const status = el('asr-codex-accounts-status');
    if (!accounts || accounts.ok === false) {
      if (wanted && !Array.from(select.options).some(option => option.value === wanted)) {
        select.append(codexAccountOption(wanted, wanted));
      }
      select.value = wanted;
      setStatus([status], t('airVoiceAsrCodexAccountsFailed'), 'err');
      return;
    }
    const options = [codexAccountOption('', t('airVoiceAsrCodexAccountAuto'))];
    const seen = new Set(['']);
    const list = Array.isArray(accounts.accounts) ? accounts.accounts : [];
    for (const account of list) {
      if (!account || account.loggedIn !== true || !isCodexAccountId(account.id) || seen.has(account.id)) continue;
      seen.add(account.id);
      options.push(codexAccountOption(account.id, account.label || account.email || account.id));
    }
    const cli = accounts.cliLogin || {};
    if (cli.loggedIn === true && !seen.has('global')) {
      seen.add('global');
      const base = t('airVoiceAsrCodexCliAccount');
      options.push(codexAccountOption('global', cli.email ? `${base} (${cli.email})` : base));
    }
    const providers = Array.isArray(accounts.providers) ? accounts.providers : [];
    for (const provider of providers) {
      if (!provider || provider.appType !== 'codex' || provider.isOfficial === true || provider.virtual) continue;
      if (typeof provider.id !== 'string') continue;
      const value = `${CODEX_PROVIDER_REF_PREFIX}${provider.id}`;
      if (!isCodexProviderRef(value) || seen.has(value)) continue;
      seen.add(value);
      const name = provider.name || provider.id;
      const kind = isBorrowedCodexProvider(provider)
        ? t('airVoiceAsrCodexProviderBorrowed')
        : t('airVoiceAsrCodexProviderCustom');
      options.push(codexAccountOption(value, `${name} · ${kind}`));
    }
    // 配置里记着的账号可能已经不在列表里（退出登录 / 线路已删除）：
    // 补一条同名选项，别让已有选择凭空消失。
    if (wanted && !seen.has(wanted)) options.push(codexAccountOption(wanted, wanted));
    select.replaceChildren(...options);
    select.value = wanted;
    setStatus([status], '', '');
  }

  function paintAsrSummary(asr, status) {
    const node = el('asr-summary');
    if (!node) return;
    const full = {
      local: t('airVoiceLocalTitle'),
      whisper: 'Whisper',
      codex: t('airVoiceAsrNameCodex'),
      openai: t('airVoiceAsrNameOpenai'),
      volcano: t('airVoiceAsrNameVolcano'),
      funasr: t('airVoiceAsrNameFunasr'),
    };
    const short = {
      local: t('airVoiceAsrShortLocal'),
      codex: t('airVoiceAsrShortCodex'),
      openai: t('airVoiceAsrShortOpenai'),
      volcano: t('airVoiceAsrShortVolcano'),
      funasr: t('airVoiceAsrShortFunasr'),
    };
    const provider = asr.provider || 'auto';
    const resolved = provider === 'auto' ? status.default : provider;
    const ready = ['local', ...ASR_PROVIDERS, 'whisper']
      .filter(name => status[name]?.ready).map(name => short[name] || 'Whisper');
    const current = full[resolved] || t('airVoiceAsrNotConfigured');
    node.textContent = t('airVoiceAsrSummary', { provider: current })
      + (resolved && full[resolved] && !status[resolved]?.ready ? ' · ' + t('airVoiceAsrNotConfigured') : '')
      + (ready.length ? t('airVoiceAsrSummaryReady', { list: ready.join(t('airVoiceAsrListSep')) })
        : t('airVoiceAsrSummaryNone'));
    node.style.color = status[resolved]?.ready ? 'var(--text)' : 'var(--accent)';
  }

  // ── 语音输入能不能用 ─────────────────────────────────────────────────
  // 同 src/voice/readiness.js 的口径：本地模型就绪，或任何一家云端（Whisper / 精修 key
  // 也能转写 / 四家流式）配了凭据，就算能用。都没有时面板顶上挂一条，并把 ASR 那块
  // 展开到本地模型 —— 用户从麦克风那张引导卡点「改用云端」过来，第一眼就该看见要填哪。
  let setupExpanded = false;
  function paintSetup(data, status) {
    const node = el('air-voice-setup');
    if (!node) return;
    const dl = (status.local && status.local.download) || {};
    const cloud = !!(data.hasWhisperKey || data.hasKey)
      || ASR_PROVIDERS.some(name => status[name] && status[name].ready);
    const ready = !!(status.local && status.local.ready) || cloud;
    node.hidden = ready;
    if (ready) return;
    const canDownload = dl.state === 'missing' || dl.state === 'failed';
    el('air-voice-setup-text').textContent = dl.state === 'downloading'
      ? t('airVoiceSetupDownloading')
      : canDownload ? t('airVoiceSetupMissing') : t('airVoiceSetupCloudOnly');
    el('air-voice-setup-action').hidden = !canDownload;
    if (!setupExpanded) {
      setupExpanded = true;
      setAsrOpen(true);
    }
  }

  function setupBanner() {
    const node = make('div', null, 'air-voice-setup');
    node.id = 'air-voice-setup';
    node.hidden = true;
    const text = make('p');
    text.id = 'air-voice-setup-text';
    const go = button(t('airVoiceLocalDownload'), () => localModelAction('download'), 'primary');
    go.id = 'air-voice-setup-action';
    node.append(text, go);
    return node;
  }

  function apply(data, codexAccounts = null) {
    paintTts(data.tts);
    const asr = data.asr || {};
    const status = asr.status || {};
    setValue('vs-base-url', data.baseUrl);
    setKeyHint('vs-api-key', data.hasKey, 'sk-or-v1-...');
    setValue('vs-model', data.model);
    setValue('ws-base-url', data.whisperBaseUrl);
    setKeyHint('ws-api-key', data.hasWhisperKey, t('airVoiceWhisperKeyHint'));
    setValue('ws-model', data.whisperModel);
    setValue('ws-language', data.whisperLanguage || 'zh');
    setValue('ws-prompt', data.whisperPrompt);
    setAsrProvider(asr.provider || '');
    setKeyHint('asr-openai-key', asr.hasOpenaiKey, 'sk-...');
    setValue('asr-openai-url', asr.openaiUrl);
    setValue('asr-openai-model', asr.openaiModel);
    setKeyHint('asr-volc-appid', asr.hasVolcAppId, t('airVoicePhVolcAppId'));
    setKeyHint('asr-volc-token', asr.hasVolcToken, t('airVoicePhVolcToken'));
    setValue('asr-volc-resource', asr.volcResourceId);
    setValue('asr-volc-url', asr.volcUrl);
    setValue('asr-funasr-url', asr.funasrUrl);
    setValue('asr-funasr-mode', asr.funasrMode);
    paintCodexAccounts(codexAccounts, asr.codexAccountId || '');
    setBadge('asr-codex-badge', status.codex && status.codex.ready);
    setBadge('asr-openai-badge', status.openai && status.openai.ready);
    setBadge('asr-volc-badge', status.volcano && status.volcano.ready);
    setBadge('asr-funasr-badge', status.funasr && status.funasr.ready);
    paintRuntime(status.local);
    paintLocalModel(status.local && status.local.download);
    paintAsrSummary(asr, status);
    paintSetup(data, status);
  }

  // 官方账号与 Codex 线路分别拉取；两路都失败才返回 null，由
  // paintCodexAccounts 挂失败提示 —— 这一路失败不能冒泡到 load() 的 catch，
  // 否则整块语音设置都会显示成加载失败。
  async function fetchCodexAccounts() {
    let official = null;
    let catalog = null;
    try { official = await context.api('/api/codex/accounts'); } catch (_) {}
    try { catalog = await context.api('/api/providers?appType=codex'); } catch (_) {}
    if (!official && !catalog) return null;
    if (official && official.ok === false && !catalog) return official;
    return {
      ...(official || {}),
      ok: official ? official.ok !== false : true,
      accounts: Array.isArray(official && official.accounts) ? official.accounts : [],
      cliLogin: (official && official.cliLogin) || {},
      providers: Array.isArray(catalog && catalog.providers) ? catalog.providers : [],
    };
  }

  async function load() {
    const error = el('air-voice-error');
    if (error) { error.textContent = ''; error.hidden = true; }
    try {
      const auxNode = el('voice-aux-model');
      // The auxiliary endpoint is optional. It must not block the microphone settings.
      Promise.resolve().then(() => context.api('/api/aux/config')).then(config => {
        auxNode.textContent = config?.model || '—';
      }).catch(() => { auxNode.textContent = t('voiceUnknown'); });
      const [data, codexAccounts] = await Promise.all([
        context.api('/api/settings/voice'),
        fetchCodexAccounts(),
      ]);
      apply(data || {}, codexAccounts);
    } catch (err) {
      if (error) {
        error.textContent = t('airAdminLoadFailed', { message: err.message || String(err) });
        error.hidden = false;
      }
    }
  }

  function setAsrOpen(open) {
    asrOpen = open;
    const body = el('air-voice-asr-body');
    if (body) body.hidden = !open;
    const toggle = el('air-voice-asr-toggle');
    if (toggle) toggle.textContent = open ? t('airVoiceAsrCollapse') : t('airVoiceAsrExpand');
  }

  // ── 写回 ─────────────────────────────────────────────────────────────
  // 保存只提交当前展开的表单，避免一并修改另一张卡片中的配置。
  async function saveVoice(prefix) {
    const status = [el(prefix + '-status')];
    const buttons = [el(prefix + '-save')];
    const body = {};
    const put = (key, id) => { const value = trim(id); if (value) body[key] = value; };
    if (prefix === 'vs') {
      put('baseUrl', 'vs-base-url');
      put('apiKey', 'vs-api-key');
      put('model', 'vs-model');
    } else {
      put('whisperBaseUrl', 'ws-base-url');
      put('whisperApiKey', 'ws-api-key');
      put('whisperModel', 'ws-model');
      body.whisperLanguage = trim('ws-language');
      body.whisperPrompt = trim('ws-prompt');
    }

    if (!Object.keys(body).length) { setStatus(status, t('airVoiceNoChanges'), ''); return; }
    buttons.forEach(node => { node.disabled = true; });
    setStatus(status, t('airAdminSaving'), '');
    try {
      await context.api('/api/settings/voice', body);
      setStatus(status, t('saved'), 'ok');
      context.notice(t('airVoiceSavedNotice'));
      // 存完重新读一次：服务端回显才是唯一真相，也顺手清掉刚填进去的明文密钥。
      await load();
    } catch (err) {
      setStatus(status, t('saveFailed', { error: err.message || String(err) }), 'err');
    } finally {
      buttons.forEach(node => { node.disabled = false; });
    }
  }

  async function saveAsr() {
    const status = el('asr-status');
    const asr = { provider: trim('asr-provider') }; // provider 永远带上
    const put = (key, id) => { const value = trim(id); if (value) asr[key] = value; };
    if (asr.provider === 'openai') {
      put('openaiApiKey', 'asr-openai-key');
      put('openaiUrl', 'asr-openai-url');
      put('openaiModel', 'asr-openai-model');
    } else if (asr.provider === 'volcano') {
      put('volcAppId', 'asr-volc-appid');
      put('volcAccessToken', 'asr-volc-token');
      put('volcResourceId', 'asr-volc-resource');
      put('volcUrl', 'asr-volc-url');
    } else if (asr.provider === 'funasr') {
      put('funasrUrl', 'asr-funasr-url');
      put('funasrMode', 'asr-funasr-mode');
    } else if (asr.provider === 'codex') {
      const account = trim('asr-codex-account');
      asr.codexAccountId = isCodexAccountRef(account) ? account : '';
    }
    try {
      await context.api('/api/settings/voice', { asr });
      setStatus([status], t('saved'), 'ok');
      context.notice(t('airVoiceAsrSavedNotice'));
      await load();
    } catch (err) {
      setStatus([status], t('saveFailed', { error: err.message || String(err) }), 'err');
    }
  }

  function render(host, ctx) {
    context = ctx;
    const wrap = make('div', null, 'air-voice');
    wrap.append(style);
    const error = make('p', null, 'admin-empty error air-voice-error');
    error.id = 'air-voice-error';
    error.hidden = true;
    const refine = make('section', null, 'admin-panel');
    refine.append(make('h3', t('airVoiceRefineTitle')), make('p', t('airVoiceRefineDesc'), 'air-voice-desc'));
    const model = make('strong', '—');
    model.id = 'voice-aux-model';
    refine.append(row(t('voiceAuxModel'), model));
    wrap.append(error, setupBanner(), asrCard(), refine, ttsCard(), qwenCard(),
      whisperCard(), openrouterCard());
    host.replaceChildren(wrap);
    // qwen 那块是纯 id 驱动的：DOM 已经就位，这时挂上它（initialize 会设 notify 并立刻
    // loadPanel），之后每次 refresh() 只要再调一次 loadPanel 就行，不会重复绑事件。
    void root.MultiCCManageQwenAudio?.initialize({ notify: ctx.notice });
    return load();
  }

  // 工具条那颗「刷新」落到这里：qwen 那块自己拉它那几条接口（runtime / gateway），
  // 跟着这一轮一起重画 —— 它装完运行时状态就在那一行里，不重拉的话按钮文案会停在旧值。
  // render() 不需要走这一条：initialize() 里已经 loadPanel 过一次了。
  function refresh() {
    void root.MultiCCManageQwenAudio?.loadPanel();
    return load();
  }

  root.MultiCCAirVoice = Object.freeze({ render, refresh });
})(typeof window !== 'undefined' ? window : null);
