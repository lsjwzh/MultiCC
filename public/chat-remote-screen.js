// 「🖥 屏幕」常驻入口：实时看本机主屏、远程操作、冻结一帧去标注对话。
// 服务端见 src/remote-screen.js（取帧 / 输入 / 冻结截图三条路由）。
// 帧循环是「上一帧到了才拉下一帧」：网速慢时自动降帧，不会堆积请求。
// 独立文件：chat.html / chat.js 是行数棘轮文件。
(function (global) {
  'use strict';
  if (typeof document === 'undefined') return;
  // Air opens the screen from its navigation or over a modal project form.
  const embedded = document.currentScript?.hasAttribute('data-embedded');

  const tr = (key, fallback, params) => {
    const out = typeof global.t === 'function' ? global.t(key, params) : '';
    if (out && out !== key) return out;
    return params ? fallback.replace(/\{(\w+)\}/g, (m, k) => (k in params ? String(params[k]) : m)) : fallback;
  };
  const tok = url => (typeof global.withToken === 'function' ? global.withToken(url) : url);
  const ERR_KEYS = {
    'screen-locked': ['rsErrLocked', '屏幕已锁定'],
    'user-stopped': ['rsErrStopped', '本机按了 Esc 急停，点「解除急停」后才能继续操作'],
    busy: ['rsErrBusy', '另一个会话正在操作电脑'],
    'protected-app': ['rsErrProtected', '目标是受保护的 App（密码 / 系统设置），需本人操作'],
    'agent-unreachable': ['rsErrAgent', 'MultiCC Agent 未运行'],
    'accessibility-not-granted': ['rsErrAx', 'MultiCC Agent 未获辅助功能授权，无法远程操作'],
    'screen-recording-not-granted': ['rsErrSr', 'MultiCC Agent 未获屏幕录制授权，无法看到画面'],
    'platform-unsupported': ['rsErrPlatform', '这台机器上的桌面 Agent 还不支持远程屏幕'],
    'no-display': ['rsErrNoDisplay', '桌面 Agent 连不上这台机器的图形界面（X server）：它需要在已登录的桌面会话里运行'],
    'wayland-session': ['rsErrWayland', '这台 Linux 正在用 Wayland 会话，远程屏幕只支持 X11：注销后在登录界面选「Xorg / X11」会话'],
    interrupted: ['rsErrInterrupted', '操作被中途停下，可能已执行了一部分：先看一眼画面再继续'],
    'clipboard-unavailable': ['rsErrClipboard', '桌面 Agent 版本较旧，更新 MultiCC Agent 后可用剪贴板同步'],
  };
  const errText = data => {
    // 没装 agent 的平台（Linux 不像 macOS 会随服务端自动装）要说清怎么装，而不只是「未运行」。
    if (data && data.error === 'agent-unreachable' && caps && caps.installHint) {
      return tr('rsErrAgentInstall', '桌面 Agent 未运行：在这台机器上执行 {cmd}', { cmd: caps.installHint });
    }
    const pair = ERR_KEYS[data && data.error];
    return pair ? tr(pair[0], pair[1]) : (data && (data.message || data.error)) || tr('rsErrUnknown', '操作失败');
  };
  // ⌘ 只是 Mac 的写法：按键串要跟本机 desktop agent 所在平台一致（画像见 native/remote/src/host.rs），
  // 所以先按 ⌘ 写一遍，出这一行时再按能力画像换成 Ctrl。
  const KEYS = [
    ['⏎', 'return'], ['Esc', 'escape'], ['Tab', 'tab'], ['⌫', 'delete'], ['Space', 'space'],
    ['←', 'left'], ['↑', 'up'], ['↓', 'down'], ['→', 'right'],
    ['⌘A', 'cmd+a'], ['⌘C', 'cmd+c'], ['⌘V', 'cmd+v'], ['⌘Z', 'cmd+z'],
    // 浏览器自己会吃掉这几个组合键，页面上收不到 keydown：只能走键栏芯片。
    ['⌘Tab', 'cmd+tab'], ['⌘W', 'cmd+w'], ['⌘T', 'cmd+t'], ['⌘N', 'cmd+n'], ['⌘Q', 'cmd+q'],
  ];
  // 修饰键芯片：点一下 = 一次性（作用于下一次指针按下 / 按键后自动松开），
  // 连点两下 = 锁定，点亮时再点 = 释放。流式模式发真 KeyEvent，兼容模式进 mods。
  const CHIPS = [
    ['shift', '⇧', 'rsModShift', 'Shift'],
    ['cmd', '⌘', 'rsModCmd', 'Command（⌘）'],
    ['alt', '⌥', 'rsModAlt', 'Option（⌥）'],
    ['ctrl', '⌃', 'rsModCtrl', 'Control（⌃）'],
  ];

  let ov = null;
  let s = null;
  // 本机桌面 Agent 的能力画像。取不到（老 server / 一次请求失败）时按 Mac 处理：宁可把
  // 入口显出来（点开自然报错），也不要因为一次探测失败就把功能藏了。
  let caps = null;
  async function loadCaps() {
    if (caps) return caps;
    try {
      const res = await fetch(tok('/api/remote-screen/capabilities'), { cache: 'no-store' });
      if (res.ok) caps = await res.json();
    } catch {}
    return caps;
  }
  const unsupported = () => !!caps && caps.supported === false;
  const ctrlMod = () => !!caps && caps.modifier === 'ctrl';
  function keyRow() {
    return KEYS.map(([label, keys]) => [ctrlMod() ? label.replace('⌘', 'Ctrl') : label,
      ctrlMod() && keys.startsWith('cmd+') ? 'ctrl+' + keys.slice(4) : keys]);
  }

  function el(tag, cls, text) {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text != null) node.textContent = text;
    return node;
  }
  function btn(text, title, onClick, cls) {
    const b = el('button', 'rs-btn' + (cls ? ' ' + cls : ''), text);
    b.type = 'button';
    if (title) b.title = title;
    b.addEventListener('click', onClick);
    return b;
  }

  function status(text, isError) {
    if (!s) return;
    s.status.textContent = text || '';
    s.status.classList.toggle('err', !!isError);
    if (isError) s.errAt = Date.now();
    if (isError && s.toolbarHidden) setToolbarHidden(false);
  }

  async function input(body, onUnsupported) {
    try {
      const res = await fetch(tok('/api/remote-screen/input'), {
        method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok || data.ok === false) {
        if (onUnsupported && (data.error === 'unsupported' || /^(unknown op|op not allowed)/.test(data.error || ''))) {
          onUnsupported();
          return false;
        }
        status(errText(data), true);
        if (s) s.unhalt.hidden = data.error !== 'user-stopped';
        return false;
      }
      if (s) s.unhalt.hidden = true;
      kick();
      return true;
    } catch (error) {
      status(String(error.message || error), true);
      return false;
    }
  }

  async function refreshWake(current = s) {
    if (!current || current.waking || unsupported()) return;
    try {
      const res = await fetch(tok('/api/remote-screen/wake'), { cache: 'no-store' });
      const data = await res.json();
      if (s !== current || current.closed || current.waking) return;
      current.wakeBtn.disabled = !res.ok || data.canWake !== true;
      current.wakeBtn.title = data.message || '唤醒并使用已保存的密码解锁屏幕';
      if (Date.now() - (current.wakeResultAt || 0) < 8000) return;
      current.wakeHint.textContent = data.screenLocked === true
        ? ('屏幕已锁定。' + (data.canWake ? '点击“唤起屏幕”恢复画面。' : data.message || '请先开启自动解锁。'))
        : (!res.ok ? '暂时无法检测锁屏状态。' : '');
    } catch {
      if (s === current && !current.closed) {
        current.wakeBtn.disabled = true;
        current.wakeHint.textContent = '暂时无法检测锁屏状态。';
      }
    }
  }

  async function wakeScreen() {
    const current = s;
    if (!current || current.waking || current.wakeBtn.disabled) return;
    current.waking = true;
    current.wakeBtn.disabled = true;
    current.wakeHint.textContent = '正在唤起屏幕，请稍候…';
    try {
      const res = await fetch(tok('/api/remote-screen/wake'), { method: 'POST' });
      const data = await res.json();
      if (s !== current || current.closed) return;
      current.wakeResultAt = Date.now();
      current.wakeHint.textContent = data.message || '唤起失败，请检查本机状态后手动重试。';
      if (res.ok && data.ok === true) {
        current.paused = false;
        current.pauseBtn.textContent = '⏸ ' + tr('rsPause', '暂停');
        // 旧流可能停在锁屏前：断开后恢复 JPEG 取帧，避免仍停在黑屏。
        if (current.rfb) {
          current.input?.releaseAll();
          current.rfbIntent = true;
          current.rfb.disconnect();
          current.rfb = null;
          current.rfbWrap?.remove();
          current.rfbWrap = null;
          current.img.style.display = '';
          setControl(current.control);
        }
        kick();
        void loop();
      }
    } catch {
      if (s === current && !current.closed) { current.wakeResultAt = Date.now(); current.wakeHint.textContent = '唤起请求失败，请检查连接后手动重试。'; }
    } finally {
      current.waking = false;
      if (s === current && !current.closed) void refreshWake(current);
    }
  }

  // ── 帧循环 ──
  async function loop() {
    if (!s || s.running) return;
    s.running = true;
    const current = s;
    while (s === current && !current.closed && !s.paused && !current.rfb && !document.querySelector('.annotate-overlay')) {
      const t0 = Date.now();
      try {
        const epoch = current.regionEpoch || 0;
        const query = new URLSearchParams({ t: String(t0), ...(current.region || {}) });
        const res = await fetch(tok('/api/remote-screen/frame?' + query), { cache: 'no-store' });
        if (s !== current || current.closed) break;
        if (epoch !== current.regionEpoch) continue;
        if (!res.ok) {
          status(errText(await res.json().catch(() => ({}))), true);
          await sleep(1500);
          continue;
        }
        s.screenW = Number(res.headers.get('X-Screen-Width')) || s.screenW;
        s.screenH = Number(res.headers.get('X-Screen-Height')) || s.screenH;
        const blob = await res.blob();
        if (s !== current || current.closed) break;
        if (epoch !== current.regionEpoch) continue;
        if (current.region && !res.headers.get('X-Region-Width')) throw new Error('服务端尚不支持选区清晰化，请更新并手动重启 MultiCC');
        const url = URL.createObjectURL(blob);
        s.viewRegion = res.headers.get('X-Region-Width') ? {
          x: Number(res.headers.get('X-Region-X')), y: Number(res.headers.get('X-Region-Y')),
          width: Number(res.headers.get('X-Region-Width')), height: Number(res.headers.get('X-Region-Height')),
        } : null;
        await new Promise((resolve, reject) => { s.img.onload = resolve; s.img.onerror = reject; s.img.src = url; });
        if (s !== current || current.closed) { URL.revokeObjectURL(url); break; }
        if (epoch !== current.regionEpoch) { URL.revokeObjectURL(url); continue; }
        s.regionLoading = false;
        placeWheel(); // 图的宽高比可能变了（选区 / 从流式退回）
        if (s.lastUrl) URL.revokeObjectURL(s.lastUrl);
        s.lastUrl = url;
        const dt = Date.now() - t0;
        s.fps = s.fps ? s.fps * 0.7 + (1000 / dt) * 0.3 : 1000 / dt;
        // 错误提示停留 3 秒再被帧率覆盖。
        if (Date.now() - s.errAt > 3000) {
          const dispW = s.screenW || s.img.naturalWidth || 0;
          const dispH = s.screenH || s.img.naturalHeight || 0;
          status(`${s.viewRegion ? '局部清晰 · ' : ''}${dispW}×${dispH} · ${tr('rsFps', '{fps} 帧/秒', { fps: s.fps.toFixed(1) })}`);
        }
      } catch (error) {
        status(String(error.message || error), true);
        await sleep(1500);
      }
      if (s && s.wakeAt > Date.now()) continue;
      await sleep(Math.max(0, 200 - (Date.now() - t0)));
    }
    current.running = false;
    // 标注器盖在上面时暂停；它关了自动续上。
    if (s === current && !s.closed && !s.paused && !s.rfb) s.resumeTimer = setTimeout(loop, 600);
  }
  // 操作后立刻拉下一帧，不等节流间隔。
  function kick() { if (s) s.wakeAt = Date.now() + 1000; }
  const sleep = ms => new Promise(r => setTimeout(r, ms));

  // ── 权限门 ──
  // 远程操作要的是给 MultiCC Agent 的两个系统授权：屏幕录制（看）+ 辅助功能
  // （输入）。输入监控只影响可选的 Esc 急停，不是必需权限，不再引导。
  // 打开屏幕先查一次（GET /api/system/agent-permissions，与
  // Air 全局设置「检查授权」同源），缺就出引导条，授权勾上后自动开始出帧。
  // 勾选只能在这台 Mac 上做（/open 仅本地放行），远程访客看到的是提示文案。
  async function fetchPerms() {
    try {
      const res = await fetch(tok('/api/system/agent-permissions'));
      const data = await res.json().catch(() => ({}));
      if (!res.ok || data.ok === false || !data.applicable) return null;
      return data;
    } catch { return null; }
  }
  function paintPermBar(data) {
    if (!s || !s.permBar) return;
    s.permSnapshot = data;
    const ready = data.screenRecording === true && data.accessibility === true;
    if (ready && !s.permResult) { s.permBar.hidden = true; return; }
    s.permBar.hidden = false;
    const row = (key, label) => {
      const li = el('span', 'rs-perm-item');
      li.dataset.permission = key;
      li.append(el('span', null, `${label} ${data[key] === true ? '✓' : data[key] === false ? '✗' : '?'}`));
      if (data[key] === false && data.local) {
        li.appendChild(btn(tr('rsPermOpen', '打开设置'), '', async () => {
          await fetch(tok('/api/system/agent-permissions/open'), {
            method: 'POST', headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ permission: key }),
          }).catch(() => {});
        }, 'primary'));
      }
      return li;
    };
    s.permBar.replaceChildren(
      el('span', 'rs-perm-title', tr('rsPermTitle', '远程操作权限')),
      row('screenRecording', tr('rsPermScreen', '屏幕录制')),
      row('accessibility', tr('rsPermAx', '辅助功能')),
      el('span', 'rs-perm-result', s.permResult || ''),
      ...(!ready ? [el('span', 'rs-perm-hint', data.local
        ? tr('rsPermHint', '打开 MultiCC Agent 的开关。列表里没有时，从浮窗拖入图标或点「+」添加。已开启仍未通过时，请重启 Agent 并重新检测。')
        : tr('rsPermRemote', '授权只能在这台 Mac 上完成——请回到 Mac 前操作，或在 Air 全局设置的电源卡里点「检查授权」')),
      el('span', 'rs-perm-hint', tr('airGlobalPermissionsRecovery', '授权后可能需要重启 Agent；仍未通过时先核对 App 路径。旧签名授权失效时，需移除旧条目并重新添加当前 App。重启会短暂中断桌面操作。'))] : []),
    );
    if (data.local) {
      if (data.agentApp) s.permBar.append(el('span', 'rs-perm-hint', data.agentApp));
      s.permBar.append(btn(tr('airGlobalPermissionsRestart', '重启 Agent 并重新检测'), '', async event => {
        const current = s;
        if (!current || current.permRestarting) return;
        current.permRestarting = true;
        current.permEpoch++;
        const button = event.currentTarget;
        button.disabled = true;
        current.permResult = tr('airGlobalPermissionsRestarting', '正在重启 Agent 并读取最新状态…');
        current.permBar.querySelector('.rs-perm-result').textContent = current.permResult;
        try {
          const res = await fetch(tok('/api/system/agent-permissions/restart'), { method: 'POST' });
          const reply = await res.json();
          if (!res.ok || !reply.ok) throw new Error(reply.error || 'Agent restart failed');
          if (s === current && !current.closed) {
            current.permResult = tr('airGlobalPermissionsRestarted', 'Agent 已重启，以下为重启后的检测结果。');
            current.permApply(reply);
          }
        } catch (error) {
          if (s === current && !current.closed) {
            current.permResult = tr('airGlobalPermissionsRestartFailed', '重启 Agent 失败：{message}', { message: error.message });
            paintPermBar(current.permSnapshot);
          }
        } finally { current.permRestarting = false; button.disabled = false; }
      }));
    }
  }
  async function permissionGate(start) {
    const current = s;
    if (!current) return;
    current.permEpoch = 0;
    const apply = data => {
      if (s !== current || current.closed) return;
      paintPermBar(data || {});
      // An Esc warning is independent of the capture/input permission gate.
      if (!data || (data.screenRecording && data.accessibility)) {
        if (!current.permStarted) { current.permStarted = true; start(); }
      } else if (!current.permStarted) {
        status(tr('rsPermNeed', '请为 MultiCC Agent 授权：屏幕录制用于看画面，辅助功能用于鼠标键盘控制。'), true);
      }
    };
    current.permApply = apply;
    apply(await fetchPerms());
    if (s !== current || current.closed) return;
    let checking = false, lastCheck = Date.now();
    clearInterval(current.permTimer);
    current.permTimer = setInterval(async () => {
      if (s !== current || current.closed) { clearInterval(current.permTimer); return; }
      if (checking || current.permRestarting) return;
      if (current.permStarted && Date.now() - lastCheck < 10000) return;
      checking = true;
      const epoch = current.permEpoch;
      const again = await fetchPerms();
      checking = false;
      lastCheck = Date.now();
      if (!current.permRestarting && epoch === current.permEpoch) apply(again);
    }, 2000);
  }

  // ── 流畅模式：原版 noVNC ← /ws/remote-screen ← Agent 的 rfb.sock ──
  // Agent 里跑最小 RFB 3.8 服务（Raw 编码、逻辑分辨率、输入走原有护栏），
  // 浏览器端直接用现成客户端：缩放 / 触屏手势 / 完整键位表都不用自己写。
  // 连不上（旧 Agent / macOS<14 / vendor 缺失）或中途断开，一律回退 JPEG 轮询。
  //
  // 高清流畅模式（H.264）优先：Agent 的 VideoToolbox 硬编码经同一条 /ws/remote-screen
  // （?mode=h264）过来，浏览器 WebCodecs 解码，同样画面字节数只有 Tight/JPEG 的
  // 几分之一。chat-remote-screen-h264.js 只模仿下面用到的那截 noVNC 接口，所以后面
  // 的连接 / 回退 / 放大 / 输入代码两种模式共用。旧 Agent（没有 h264.sock）、
  // 浏览器没有 WebCodecs、或解码失败：本页之后都直接走 noVNC。
  //
  // 工具栏「高清 / 流畅」按钮让人手动二选一（记在本机浏览器），切换立即重连。
  let rfbMod = null;
  let h264Failed = false;
  const STREAM_KEY = 'multicc.remoteScreen.stream';
  function streamPref() {
    try { return localStorage.getItem(STREAM_KEY) === 'rfb' ? 'rfb' : 'h264'; } catch { return 'h264'; }
  }
  function h264Possible() {
    const H264 = global.MultiCCH264View;
    return !!(H264 && H264.supported()) && !(caps && caps.streams && caps.streams.h264 === false);
  }
  function updateStreamBtn() {
    if (!s || !s.streamBtn) return;
    const hd = streamPref() === 'h264';
    s.streamBtn.hidden = !h264Possible();
    s.streamBtn.textContent = hd ? '🎞 ' + tr('rsStreamHd', '高清') : '⚡ ' + tr('rsStreamRfb', '流畅');
  }
  async function switchStream() {
    const current = s;
    if (!current) return;
    try { localStorage.setItem(STREAM_KEY, streamPref() === 'h264' ? 'rfb' : 'h264'); } catch {}
    h264Failed = false;
    updateStreamBtn();
    // 暂停 / 局部清晰时只记住选择，下次连流生效。
    if (current.closed || current.paused || current.region) return;
    const old = current.rfb;
    if (old) {
      current.input?.releaseAll();
      // 等旧流的 disconnect 收尾（它会把图片层摆回来），再连新的，免得两者交错。
      const gone = new Promise(r => { old.addEventListener('disconnect', r, { once: true }); setTimeout(r, 1500); });
      current.rfbIntent = true;
      try { old.disconnect(); } catch {}
      await gone;
    }
    if (s !== current || current.closed || current.paused || current.region) return;
    status(tr('rsConnecting', '正在取第一帧…'));
    if (!(await startRfb())) loop();
  }
  async function startRfb() {
    const H264 = global.MultiCCH264View;
    updateStreamBtn();
    const canH264 = !h264Failed && streamPref() === 'h264' && h264Possible();
    if (canH264) {
      if (await startStream(H264, 'h264')) return true;
      h264Failed = true;
    }
    if (!s || s.closed || s.region) return false;
    try { rfbMod = rfbMod || await import('/vendor/novnc/core/rfb.js'); } catch { return false; }
    const RfbClass = rfbMod && (rfbMod.RFB || rfbMod.default);
    if (!RfbClass) return false;
    return startStream(RfbClass, 'rfb');
  }
  function h264Label(view) {
    return tr('rsLiveModeH264', '高清流畅模式') + ' · '
      + (view.transport === 'p2p' ? tr('rsViaP2P', '直连') : tr('rsViaRelay', '中继'));
  }
  async function startStream(RfbClass, kind) {
    const current = s;
    if (!s || s.closed || s.region) return false;
    const proto = location.protocol === 'https:' ? 'wss://' : 'ws://';
    let url = proto + location.host + '/ws/remote-screen' + (kind === 'h264' ? '?mode=h264' : '');
    try { if (typeof global.multiccWsUrl === 'function') url = await global.multiccWsUrl(url); } catch { return false; }
    if (s !== current || current.closed || current.region) return false;
    const wrap = el('div', 'rs-rfb');
    s.zoomer.appendChild(wrap);
    return await new Promise(resolve => {
      let settled = false;
      let rfb = null;
      const teardown = () => {
        wrap.remove();
        if (s === current) s.img.style.display = '';
        if (s && s.rfbWrap === wrap) s.rfbWrap = null;
        if (s && s.rfb === rfb) {
          s.rfb = null;
          s.kind = 'http';
          if (s.control) setControl(true); // 退回 JPEG 后提示 / 键栏按兼容模式重画
        }
      };
      const fail = () => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        try { if (rfb) rfb.disconnect(); } catch {}
        teardown();
        resolve(false);
      };
      const timer = setTimeout(fail, 6000);
      try { rfb = new RfbClass(wrap, url, { viewOnly: true, scaleViewport: true }); }
      catch { fail(); return; }
      // noVNC 1.7 的构造 options 只认 credentials/shared/repeaterID/wsProtocols，
      // viewOnly / scaleViewport 是 setter-only——构造后必须显式赋值，否则
      // canvas 永远按 framebuffer 原始尺寸显示（桌面宽视口看不出，手机竖屏
      // 右侧直接被裁），且「只看」初始态会 grab 键盘并转发指针输入。
      rfb.viewOnly = true;
      rfb.scaleViewport = true;
      if (s) s.rfb = rfb;
      s.rfbWrap = wrap;
      rfb.addEventListener('connect', () => {
        if (s !== current || current.closed || current.region) { fail(); return; }
        if (settled || !s) { settled = true; return; }
        settled = true;
        clearTimeout(timer);
        s.kind = kind;
        s.img.style.display = 'none';
        s.viewRegion = null; s.regionLoading = false;
        status(kind === 'h264' ? h264Label(rfb) : tr('rsLiveMode', '流畅模式'));
        if (!s.screenW) void ensureScreenSize(); // 轻点精确单击的坐标域要逻辑尺寸
        const cv = wrap.querySelector('canvas');
        if (cv) s.wheelRO?.observe(cv); // 画布随 framebuffer / 解码尺寸变，滚轮条跟着重排
        placeWheel();
        setControl(s.control); // 三种模式共用同一套手势 / 键栏提示
        resolve(true);
      });
      // 高清模式在直连 / 中继之间切换时刷新状态栏。
      rfb.addEventListener('transport', () => { if (s === current && s.rfb === rfb) status(h264Label(rfb)); });
      rfb.addEventListener('disconnect', () => {
        clearTimeout(timer);
        // 先把按住的键 / 按钮放掉（仍在控制模式也要发 up），再收尾换回兼容模式。
        current.input?.releaseAll();
        const intentional = current.rfbIntent;
        current.rfbIntent = false;
        teardown();
        if (!settled) { settled = true; resolve(false); return; }
        if (!intentional && s === current && !current.closed && !current.paused) {
          status(tr('rsFallback', '流式连接断开，已切回兼容模式'), true);
          loop();
        }
      });
    });
  }

  // 流畅模式下 RFB 输入被 Agent 拒绝时页面看不到错误（RFB 无错误通道），
  // 每 3 秒查一次状态，Esc 急停时亮出「解除急停」。
  function startHaltPoll(on) {
    if (!s) return;
    clearInterval(s.haltTimer);
    if (!on) return;
    s.haltTimer = setInterval(async () => {
      if (!s || !s.rfb || !s.control) { clearInterval(s.haltTimer); return; }
      try {
        const res = await fetch(tok('/api/remote-screen/input'), {
          method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ op: 'status' }),
        });
        const data = await res.json();
        const halted = !!(data && data.control && data.control.halted);
        s.unhalt.hidden = !halted;
        if (halted) status(tr('rsErrStopped', '本机按了 Esc 急停，点「解除急停」后才能继续操作'), true);
      } catch {}
    }, 3000);
  }

  // ── 指针 → 屏幕坐标（图上 1px = 1 逻辑点）──
  function toScreen(ev) {
    const r = s.img.getBoundingClientRect();
    const iw = s.img.naturalWidth || s.screenW, ih = s.img.naturalHeight || s.screenH;
    if (!(iw > 0 && ih > 0)) return null;
    // object-fit: contain 的实际绘制区域
    const scale = Math.min(r.width / iw, r.height / ih);
    const dw = iw * scale, dh = ih * scale;
    const ox = r.left + (r.width - dw) / 2, oy = r.top + (r.height - dh) / 2;
    const area = s.viewRegion || { x: 0, y: 0, width: s.screenW || iw, height: s.screenH || ih };
    const u = (ev.clientX - ox) / dw, v = (ev.clientY - oy) / dh;
    if (u < 0 || v < 0 || u > 1 || v > 1) return null;
    const x = area.x + u * area.width, y = area.y + v * area.height;
    return { x: Math.round(x), y: Math.round(y), cx: ev.clientX, cy: ev.clientY };
  }
  function ripple(cx, cy) {
    const dot = el('span', 'rs-ripple');
    dot.style.left = cx + 'px';
    dot.style.top = cy + 'px';
    ov.appendChild(dot);
    setTimeout(() => dot.remove(), 600);
  }

  // ── 三种模式的输入适配器（手势与键盘全在 chat-remote-input.js 那一层）──
  //
  // 高清：H264View.sendPointer/sendKey，clientToInput 负责逻辑点换算。
  // 流畅：noVNC 恒 viewOnly（它自己的指针 / 键盘 / 手势全部早退），这里直接用
  //       RFB.messages.pointerEvent/keyEvent 往同一条 socket 写，坐标用
  //       Display.absX/absY（framebuffer 像素）；Cursor 伪编码照旧，本地鼠标
  //       看到的准星形状不变。
  // 兼容：HTTP input。pointer 只认 mask 0/1，中键 / 右键在落点上改成一次
  //       click.button（Agent 的 drag 没有 button 字段，中/右键本来就拖不了）。
  function streamAdapter() {
    const view = s.rfb;
    const kind = s.kind === 'rfb' ? 'rfb' : 'h264';
    const RfbClass = rfbMod && (rfbMod.RFB || rfbMod.default);
    const messages = RfbClass && RfbClass.messages;
    const canvas = s.rfbWrap?.querySelector('canvas') || null;
    const live = () => !!s && s.rfb === view;
    return {
      kind,
      point(cx, cy) {
        if (kind === 'h264') return view.clientToInput(cx, cy);
        const disp = view._display;
        if (!disp || !canvas) return null;
        const r = canvas.getBoundingClientRect();
        if (!r.width || !r.height) return null;
        if (cx < r.left || cx > r.right || cy < r.top || cy > r.bottom) return null;
        const x = Math.max(0, Math.min(disp.width - 1, disp.absX(cx - r.left)));
        const y = Math.max(0, Math.min(disp.height - 1, disp.absY(cy - r.top)));
        return { x: Math.round(x), y: Math.round(y) };
      },
      pointer(mask, x, y) {
        if (!live()) return;
        if (kind === 'h264') { view.sendPointer(mask, x, y); return; }
        if (messages && view._sock) messages.pointerEvent(view._sock, x, y, mask);
      },
      wheel(bit, x, y, held) {
        if (!live()) return;
        if (kind === 'h264') { view.sendPointer(held | bit, x, y); view.sendPointer(held, x, y); return; }
        if (messages && view._sock) {
          messages.pointerEvent(view._sock, x, y, held | bit);
          messages.pointerEvent(view._sock, x, y, held);
        }
      },
      key(down, ks) {
        if (!live()) return;
        if (kind === 'h264') { view.sendKey(down, ks); return; }
        if (messages && view._sock) messages.keyEvent(view._sock, ks, down ? 1 : 0);
      },
    };
  }

  // 兼容模式的 HTTP 通道：pointer 样本按 mask 边沿合并（拖动时不刷屏），
  // 老服务端不认识 pointer 时退回 click/drag。
  function httpAdapter() {
    const viewer = global.crypto?.randomUUID?.() || Date.now().toString(36) + Math.random().toString(36).slice(2);
    const mods = () => (s && s.input ? s.input.mods() : []);
    const withMods = body => { const m = mods(); return m.length ? { ...body, mods: m } : body; };
    const pending = [];
    let sending = false, queuedMask = 0, drained = Promise.resolve();
    let legacy = false, legacyDown = null;
    let pressMask = 0, downMask = 0, downAt = null;
    const legacyPointer = async body => {
      if (body.mask === 1) { legacyDown ||= body; return; }
      const start = legacyDown; legacyDown = null;
      if (!start) return;
      const drag = Math.hypot(body.x - start.x, body.y - start.y) > 8;
      await input(withMods({ op: drag ? 'drag' : 'click', x: start.x, y: start.y,
        ...(drag ? { x2: body.x, y2: body.y, ms: 350 } : {}) }));
    };
    const sample = (mask, x, y) => {
      const edge = mask !== queuedMask;
      queuedMask = mask;
      const body = withMods({ op: 'pointer', viewer, mask, x, y, edge });
      if (!edge && pending.length && !pending[pending.length - 1].edge) pending[pending.length - 1] = body;
      else pending.push(body);
      if (sending) return;
      sending = true;
      drained = (async () => {
        try {
          while (pending.length) {
            const { edge: _, ...rest } = pending.shift();
            if (!legacy) await input(rest, () => { legacy = true; });
            if (legacy) await legacyPointer(rest);
          }
        } finally { sending = false; }
      })();
    };
    return {
      kind: 'http',
      point: (cx, cy) => toScreen({ clientX: cx, clientY: cy }),
      pointer(mask, x, y) {
        if (mask === 1) { pressMask = 1; sample(1, x, y); return; }
        if (mask === 2 || mask === 4) {
          // 中/右键按下：只记落点，等抬起时发 click.button。
          if (!pressMask) { pressMask = mask; downMask = mask; downAt = { x, y }; }
          return;
        }
        if (pressMask === 2 || pressMask === 4) {
          const at = downAt || { x, y };
          const button = downMask === 4 ? 'right' : 'middle';
          pressMask = 0; downMask = 0; downAt = null;
          void input(withMods({ op: 'click', x: at.x, y: at.y, button }));
          return;
        }
        pressMask = 0;
        sample(0, x, y);
      },
      // 兼容模式没有轮齿脉冲：输入层把两个轴的累积格数直接换算成 scroll 的量。
      scroll(amount, amountX, x, y) {
        if (!amount && !amountX) return;
        void input(withMods({ op: 'scroll', x, y, amount, ...(amountX ? { amountX } : {}) }));
      },
      key() {},
      press: keys => input(withMods({ op: 'press', keys })),
      type: text => input({ op: 'type', text }),
      flush: () => drained,
    };
  }

  function adapterFor() {
    if (!s) return null;
    if (s.rfb) return streamAdapter();
    return s.httpAdapter || (s.httpAdapter = httpAdapter());
  }

  // ── 双指捏合缩放（手机上小目标点不准）──
  // 双指只动本地视图（捏合 + 平移），一根字节都不发给 Mac；放大后单指仍是鼠标，
  // 拖到画面边缘会自己平移视图。双击不再复位，右下角常驻「1×」按钮是唯一退路。
  const zoom = { scale: 1, tx: 0, ty: 0 };
  function applyZoom() {
    if (!s || !s.zoomer) return;
    if (zoom.scale <= 1.001) { zoom.scale = 1; zoom.tx = 0; zoom.ty = 0; }
    s.zoomer.style.transform = zoom.scale === 1
      ? '' : `translate(${zoom.tx}px, ${zoom.ty}px) scale(${zoom.scale})`;
    if (s.zoomBadge) {
      // 双击不再复位缩放，这个常驻按钮就是回到 1× / 全屏的唯一入口。
      s.zoomBadge.hidden = zoom.scale === 1 && !s.region;
      s.zoomBadge.textContent = s.region
        ? tr('rsZoomRegion', '全屏 · {pct}%', { pct: Math.round(zoom.scale * 100) })
        : tr('rsZoomOneX', '1×');
      if (s.zoomBadge.dataset) s.zoomBadge.dataset.scale = String(zoom.scale);
    }
    if (s.zoomValue) s.zoomValue.textContent = Math.round(zoom.scale * 100) + '%';
    if (s.zoomOut) s.zoomOut.disabled = zoom.scale <= 1;
    if (s.zoomIn) s.zoomIn.disabled = zoom.scale >= 5;
    if (s.panBtn) s.panBtn.disabled = zoom.scale <= 1;
    if (zoom.scale <= 1 && s.panOn) setPanMode(false);
  }
  function clampPan() {
    const st = s && s.stage;
    if (!st) return;
    zoom.tx = Math.min(0, Math.max(st.clientWidth * (1 - zoom.scale), zoom.tx));
    zoom.ty = Math.min(0, Math.max(st.clientHeight * (1 - zoom.scale), zoom.ty));
  }
  function clearTransform() { zoom.scale = 1; zoom.tx = 0; zoom.ty = 0; applyZoom(); }
  function resetZoom() {
    s?.input?.releaseAll();
    if (s?.region) {
      s.region = null; s.regionEpoch++; s.regionLoading = true;
      s.paused = false; s.pauseBtn.textContent = '⏸ ' + tr('rsPause', '暂停');
      kick(); void loop();
    }
    clearTransform();
  }

  // 框选从当前图/画布的真实绘制区域反算逻辑屏幕矩形；服务端重新
  // 截原图后裁剪，选区以独立图像 fit 显示，不复用低分辨率全屏像素。
  function setBoxSel(on) {
    if (!s || s.closed || s.regionLoading) return;
    if (on) { setPanMode(false); setPanel(null); }
    s.boxSelOn = on;
    s.boxBtn.classList.toggle('rs-boxon', on);
    s.stage.classList.toggle('rs-boxsel', on);
    if (s.boxRect) s.boxRect.hidden = true;
    placeWheel();
    if (on) status(tr('rsBoxSelHint', '在画面上拖动圈选要看清的区域，画完自动退出'));
  }
  // 框选：输入层只报原始 client 坐标，这里负责画矩形，再把 stage 局部坐标交给裁剪。
  function boxBegin(cx, cy) {
    if (!s) return;
    s.boxOrigin = s.stage.getBoundingClientRect();
    s.boxFrom = { x: cx, y: cy };
    paintBoxRect(cx, cy, cx, cy);
  }
  function paintBoxRect(x0, y0, x1, y1) {
    if (!s || !s.boxRect) return;
    const r = s.boxOrigin || s.stage.getBoundingClientRect();
    s.boxRect.hidden = false;
    s.boxRect.style.left = Math.min(x0, x1) - r.left + 'px';
    s.boxRect.style.top = Math.min(y0, y1) - r.top + 'px';
    s.boxRect.style.width = Math.abs(x1 - x0) + 'px';
    s.boxRect.style.height = Math.abs(y1 - y0) + 'px';
  }
  function boxFinish(x0, y0, x1, y1) {
    if (!s) return;
    const r = s.boxOrigin || s.stage.getBoundingClientRect();
    if (s.boxRect) s.boxRect.hidden = true;
    s.boxFrom = null;
    setBoxSel(false);
    // 对角线太短视为误触：退出框选但不改缩放。
    if (Math.hypot(x1 - x0, y1 - y0) < 24) {
      // 框选期间可能还按着上一个手势的按钮：先放掉，别让心跳一直续着 Mac 的按键。
      s.input?.releasePointer?.();
      return;
    }
    applyBoxZoom({ x: Math.min(x0, x1) - r.left, y: Math.min(y0, y1) - r.top },
      { x: Math.max(x0, x1) - r.left, y: Math.max(y0, y1) - r.top });
  }
  function boxCancel() {
    if (!s) return;
    // 取消框选时把还按住的按钮放掉（心跳在输入层里一起停）。
    s.input?.releasePointer?.();
    if (s.boxRect) s.boxRect.hidden = true;
    s.boxFrom = null;
    setBoxSel(false);
  }

  async function applyBoxZoom(a, b) {
    const current = s;
    if (!current || current.regionLoading) return;
    await ensureScreenSize();
    if (s !== current || current.closed) return;
    const cv = current.rfbWrap?.querySelector('canvas');
    const rect = (cv || current.img).getBoundingClientRect();
    let left = rect.left, top = rect.top, width = rect.width, height = rect.height;
    if (!cv) {
      const iw = current.img.naturalWidth || current.screenW;
      const ih = current.img.naturalHeight || current.screenH;
      const k = Math.min(width / iw, height / ih);
      const dw = iw * k, dh = ih * k;
      left += (width - dw) / 2; top += (height - dh) / 2; width = dw; height = dh;
    }
    if (!(width > 0 && height > 0 && current.screenW > 0)) return;
    const st = current.stage.getBoundingClientRect();
    const clamp = v => Math.max(0, Math.min(1, v));
    const u0 = clamp((Math.min(a.x, b.x) + st.left - left) / width);
    const u1 = clamp((Math.max(a.x, b.x) + st.left - left) / width);
    const v0 = clamp((Math.min(a.y, b.y) + st.top - top) / height);
    const v1 = clamp((Math.max(a.y, b.y) + st.top - top) / height);
    const area = current.viewRegion || { x: 0, y: 0, width: current.screenW, height: current.screenH };
    const region = { x: area.x + u0 * area.width, y: area.y + v0 * area.height,
      width: (u1 - u0) * area.width, height: (v1 - v0) * area.height };
    if (region.width < 1 || region.height < 1) return;
    current.region = region; current.regionEpoch++; current.regionLoading = true;
    if (current.rfb) {
      current.input?.releaseAll();
      current.rfbIntent = true; current.rfb.disconnect(); current.rfb = null;
      current.rfbWrap?.remove(); current.rfbWrap = null;
    }
    current.img.style.display = '';
    clearTransform(); setControl(current.control);
    status('正在获取选区原始细节…');
    // A selection always gets one fresh frame, even when the full screen was paused.
    current.paused = false;
    current.pauseBtn.textContent = '⏸ ' + tr('rsPause', '暂停');
    kick(); void loop();
  }

  // RFB 模式下帧循环不跑，X-Screen-Width 头拿不到；轻点走 HTTP input，其
  // 坐标域是屏幕逻辑点——Agent 只对 RFB PointerEvent 按该连接的倍率换算。
  // noVNC 现在会被 DesktopSize 升到全分辨率（canvas 宽=逻辑宽），但握手到
  // 升档之间、或旧 Agent 下 framebuffer 仍是半分辨率，所以照旧以探到的逻辑宽为准。
  // 连上流畅模式后探一次（HEAD 走同一 GET handler，只收响应头不收图）。
  let sizeProbe = null;
  function ensureScreenSize() {
    if (s && s.screenW) return Promise.resolve(s.screenW);
    if (!sizeProbe) {
      sizeProbe = fetch(tok('/api/remote-screen/frame'), { method: 'HEAD' })
        .then(res => {
          if (s && res.ok) {
            s.screenW = Number(res.headers.get('X-Screen-Width')) || s.screenW;
            s.screenH = Number(res.headers.get('X-Screen-Height')) || s.screenH;
          }
        })
        .catch(() => {})
        .finally(() => { sizeProbe = null; });
    }
    return sizeProbe.then(() => (s ? s.screenW : 0));
  }

  // 点亮「右键」后的下一次点击按右键发送；用掉即复位（按钮熄灭）。
  function peekRightOnce() { return !!(s && s.rightOnce); }
  function takeRightOnce() {
    const on = !!(s && s.rightOnce);
    if (on) { s.rightOnce = false; s.rightBtn.classList.remove('on'); }
    return on;
  }

  // ── 滚轮条（触屏）──
  // 画面上单指当鼠标、双指管缩放平移，滚轮单独占画面旁这根竖条：中间滚花区上下拖
  // = 连续滚（手指往下 = 内容往下 = 滚轮上，与手机滑屏同向），两端 ▲ / ▼ 点一格、
  // 按住连发。滚动落在最后点过的位置（Mac 的滚轮作用于光标下的窗口）。三种画面
  // 统一走 HTTP scroll（逻辑点域），与其它输入在 Agent 端汇合同一护栏。桌面鼠标
  // 本来就有滚轮（noVNC / 高清 / 兼容模式都接了 wheel），所以只在触屏设备显示。
  const WHEEL_STEP = 16, WHEEL_W = 36;
  const touchDevice = () => !!(global.matchMedia?.('(any-pointer: coarse)').matches || navigator.maxTouchPoints > 0);
  function wheelPoint() {
    const w = s.screenW || s.img?.naturalWidth || 0;
    const h = s.screenH || s.img?.naturalHeight || 0;
    const area = s.viewRegion || (w && h ? { x: 0, y: 0, width: w, height: h } : null);
    const p = s.cursorPt;
    if (p && (!s.viewRegion || (p.x >= area.x && p.y >= area.y && p.x < area.x + area.width && p.y < area.y + area.height))) return p;
    return area && { x: Math.round(area.x + area.width / 2), y: Math.round(area.y + area.height / 2) };
  }
  function wheelNotch(up) {
    const current = s;
    if (!current || !current.control || current.regionLoading) return;
    current.wheelPending = (current.wheelPending || 0) + (up ? 3 : -3);
    if (current.wheelBusy) return;
    current.wheelBusy = true;
    void (async () => {
      try {
        if (!current.screenW) await ensureScreenSize();
        // 一次只飞一个请求，拖得快就把攒下的格数并成一次发（每格 3 行，同 RFB 滚轮脉冲）。
        while (s === current && current.control && current.wheelPending) {
          const amount = Math.max(-60, Math.min(60, current.wheelPending));
          current.wheelPending -= amount;
          const at = wheelPoint();
          if (!at || !(await input({ op: 'scroll', x: at.x, y: at.y, amount }))) break;
        }
      } finally {
        current.wheelPending = 0; // 出错就丢掉积压，别在急停 / 断线后补滚一大截
        current.wheelBusy = false;
      }
    })();
  }
  function buildWheel() {
    const rail = el('div', 'rs-wheel');
    rail.hidden = true;
    rail.title = tr('rsWheelTitle', '滚轮：上下拖动连续滚动；点 ▲ / ▼ 滚一格，按住连续滚');
    rail.setAttribute('role', 'group');
    rail.setAttribute('aria-label', rail.title);
    const upBtn = el('button', 'rs-wheel-btn', '▲');
    const grip = el('div', 'rs-wheel-grip');
    const downBtn = el('button', 'rs-wheel-btn', '▼');
    rail.append(upBtn, grip, downBtn);
    // 输入层在 stage 捕获阶段就让开滚轮条（它还自带 pointer 事件过滤）。
    for (const type of ['pointerdown', 'pointermove', 'pointerup', 'pointercancel', 'contextmenu']) {
      rail.addEventListener(type, ev => { ev.stopPropagation(); if (type === 'contextmenu') ev.preventDefault(); });
    }
    let hold = null;
    const stopHold = () => {
      if (hold) { clearTimeout(hold.timer); clearInterval(hold.timer); hold = null; }
      rail.classList.remove('active');
    };
    const arrow = (b, up, label) => {
      b.type = 'button';
      b.setAttribute('aria-label', label);
      b.addEventListener('pointerdown', ev => {
        ev.preventDefault();
        stopHold();
        try { b.setPointerCapture(ev.pointerId); } catch {}
        rail.classList.add('active');
        wheelNotch(up);
        const h = { id: ev.pointerId, timer: 0 };
        h.timer = setTimeout(() => {
          if (hold === h) h.timer = setInterval(() => { if (rail.isConnected) wheelNotch(up); else stopHold(); }, 90);
        }, 350);
        hold = h;
      });
      for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) {
        b.addEventListener(type, ev => { if (hold && hold.id === ev.pointerId) stopHold(); });
      }
      b.addEventListener('click', ev => { if (ev.detail === 0) wheelNotch(up); }); // 键盘回车 / 空格
    };
    arrow(upBtn, true, tr('rsWheelUp', '向上滚'));
    arrow(downBtn, false, tr('rsWheelDown', '向下滚'));
    let drag = null, phase = 0;
    grip.addEventListener('pointerdown', ev => {
      ev.preventDefault();
      try { grip.setPointerCapture(ev.pointerId); } catch {}
      drag = { id: ev.pointerId, y: ev.clientY, acc: 0 };
      rail.classList.add('active');
    });
    grip.addEventListener('pointermove', ev => {
      if (!drag || ev.pointerId !== drag.id) return;
      const dy = ev.clientY - drag.y;
      drag.y = ev.clientY;
      drag.acc += dy;
      phase += dy;
      grip.style.backgroundPositionY = Math.round(phase) % 8 + 'px'; // 滚花跟着手指转
      while (Math.abs(drag.acc) >= WHEEL_STEP) {
        const up = drag.acc > 0;
        drag.acc += up ? -WHEEL_STEP : WHEEL_STEP;
        wheelNotch(up);
      }
    });
    for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) {
      grip.addEventListener(type, ev => {
        if (drag && ev.pointerId === drag.id) { drag = null; rail.classList.remove('active'); }
      });
    }
    return rail;
  }
  // 按未放大时的黑边定位（捏合时竖条不跳）：横屏放进右侧黑边、竖屏放进画面下方
  // 空白的右下角，都不挡画面；没有黑边才叠在画面右缘。规则与 App 端同一份。
  function placeWheel() {
    const rail = s && s.wheel;
    if (!rail) return;
    const show = !!(s.control && !s.boxSelOn && !s.panOn) && touchDevice();
    rail.hidden = !show;
    if (!show) return;
    const W = s.stage.clientWidth, H = s.stage.clientHeight;
    if (!W || !H) return;
    const cv = s.rfbWrap?.querySelector('canvas');
    const iw = cv ? cv.width : (s.img.naturalWidth || s.screenW);
    const ih = cv ? cv.height : (s.img.naturalHeight || s.screenH);
    const k = iw && ih ? Math.min(W / iw, H / ih) : 0;
    const padX = k ? (W - iw * k) / 2 : 0, padY = k ? (H - ih * k) / 2 : 0;
    let h, left, top;
    if (padX >= WHEEL_W + 12) {
      h = Math.min(260, H * 0.6); left = W - padX + (padX - WHEEL_W) / 2; top = (H - h) / 2;
    } else if (padY >= 112) { // 竖条至少 96 高：两端箭头 + 一截滚花区
      h = Math.min(220, padY - 16); left = W - WHEEL_W - 8; top = H - padY + (padY - h) / 2;
    } else {
      h = Math.max(Math.min(120, H - 16), Math.min(220, H * 0.5)); left = W - WHEEL_W - 6; top = (H - h) / 2;
    }
    const at = [left, top, h].map(Math.round);
    if (rail.dataset.at === at.join(',')) return;
    rail.dataset.at = at.join(',');
    rail.style.left = at[0] + 'px';
    rail.style.top = at[1] + 'px';
    rail.style.height = at[2] + 'px';
  }

  function setControl(on) {
    if (!on) s.input?.releaseAll();
    s.control = on;
    s.modeBtn.textContent = on ? '🖱 ' + tr('rsControl', '可操作') : '👁 ' + tr('rsViewOnly', '只看');
    s.modeBtn.classList.toggle('on', on);
    ov.classList.toggle('rs-control', on);
    if (s.keyboardBtn) s.keyboardBtn.disabled = !on;
    if (s.rightBtn) s.rightBtn.disabled = !on;
    if (!on) {
      if (s.panel === 'keyboard') setPanel(null);
      s.rightOnce = false;
      s.rightBtn?.classList.toggle('on', false);
    }
    if (s.peek) s.peek.textContent = (on ? tr('rsControl', '可操作') : tr('rsViewOnly', '只看')) + ' · ' + tr('rsShowToolbar', '展开工具栏');
    placeWheel();
    paintChips();
    s.keybar.hidden = !on || s.panel !== 'keyboard';
    s.hint.textContent = on
      ? tr('rsDesktopInputHint', '点击、拖动和滚轮直接操作远端；“画面”中可放大或移动视野。系统拦截的组合键可通过“键盘”发送。')
      : global.MultiCCChatAnnotator
        ? tr('rsViewHint', '只看模式：不会向本机发送任何操作。「✎ 标注」可冻结画面后标注对话')
        : tr('rsStandaloneViewHint', '当前为只看模式。点击工具栏的「只看」即可操作这台电脑。');
    if (s.rfb) {
      // 流畅模式：noVNC 恒为只看——指针 / 键盘 / 手势全部由 chat-remote-input.js
      // 这一层发（noVNC 自己的手势会把捏合译成 Ctrl+滚轮，还会改写 ⌘/⌥）。
      s.rfb.viewOnly = true;
      startHaltPoll(on);
    }
  }

  // 桌面工具按需展开，浮层不改变舞台尺寸，也不接管远端的键鼠输入。
  function setPanel(name) {
    if (!s) return;
    if (name === 'keyboard' && !s.control) return;
    s.input?.releaseAll();
    if (name) { setToolbarHidden(false); setPanMode(false); if (s.boxSelOn) setBoxSel(false); }
    s.panel = name;
    for (const [key, panel, button] of s.panels || []) {
      panel.hidden = key !== name;
      button.setAttribute('aria-expanded', String(key === name));
      button.classList.toggle('selected', key === name);
    }
  }

  function setToolbarHidden(hidden) {
    if (!s?.head) return;
    s.toolbarHidden = hidden;
    if (hidden) setPanel(null);
    s.head.hidden = hidden;
    s.peek.hidden = !hidden;
    s.peek.setAttribute('aria-expanded', String(!hidden));
  }

  function setViewScale(scale) {
    if (!s || s.regionLoading) return;
    s.input?.releaseAll();
    const next = Math.max(1, Math.min(5, scale));
    const ratio = next / zoom.scale;
    zoom.tx = s.stage.clientWidth / 2 - (s.stage.clientWidth / 2 - zoom.tx) * ratio;
    zoom.ty = s.stage.clientHeight / 2 - (s.stage.clientHeight / 2 - zoom.ty) * ratio;
    zoom.scale = next;
    clampPan(); applyZoom();
  }

  function setPanMode(on) {
    if (!s?.panSurface) return;
    s.input?.releaseAll();
    s.panOn = on && zoom.scale > 1;
    s.panDrag = null;
    s.panSurface.hidden = !s.panOn;
    s.panNotice.hidden = !s.panOn;
    s.panBtn.classList.toggle('selected', s.panOn);
    s.panBtn.setAttribute('aria-pressed', String(s.panOn));
    placeWheel();
  }

  async function toggleFullscreen() {
    const current = s, overlay = ov;
    if (!current || current.fullscreenPending) return;
    current.input?.releaseAll();
    current.fullscreenPending = true;
    try {
      if (document.fullscreenElement === overlay) await document.exitFullscreen();
      else await overlay.requestFullscreen();
    } catch {
      if (s === current) status(tr('rsFullscreenFailed', '无法进入全屏，请使用浏览器或桌面窗口的全屏按钮'), true);
    } finally {
      current.fullscreenPending = false;
      // 请求返回前关闭了远控时，不让已经移除的画面占住全屏。
      if (s !== current && document.fullscreenElement === overlay) void document.exitFullscreen().catch(() => {});
    }
  }

  function buildTools(head, title, statusEl, releaseBtn) {
    s.head = head;
    s.panels = [];
    const panel = (name, label, node) => {
      node.id = 'rs-panel-' + name;
      node.hidden = true;
      node.setAttribute('aria-label', label);
      const button = btn(label, '', () => setPanel(s.panel === name ? null : name), 'rs-' + name + '-toggle');
      button.setAttribute('aria-controls', node.id);
      button.setAttribute('aria-expanded', 'false');
      s.panels.push([name, node, button]);
      return button;
    };
    const view = el('div', 'rs-panel rs-view-panel');
    const tools = el('div', 'rs-panel rs-tools-panel');
    s.viewBtn = panel('view', tr('rsViewTools', '画面'), view);
    s.toolsBtn = panel('tools', tr('rsTools', '控制中心'), tools);
    s.keyboardBtn = panel('keyboard', tr('rsKeyboard', '键盘'), s.keybar);
    const group = (parent, label, ...nodes) => {
      const section = el('div', 'rs-tool-group');
      section.append(el('div', 'rs-tool-label', label), ...nodes);
      parent.appendChild(section);
    };
    s.zoomValue = el('output', 'rs-zoom-value', '100%');
    s.zoomOut = btn('−', tr('rsZoomOut', '缩小画面'), () => setViewScale(zoom.scale / 1.25), 'rs-zoom-out');
    s.zoomIn = btn('+', tr('rsZoomIn', '放大画面'), () => setViewScale(zoom.scale * 1.25), 'rs-zoom-in');
    s.panBtn = btn(tr('rsPanView', '拖动画面'), '', () => { setPanel(null); setPanMode(!s.panOn); }, 'rs-pan-toggle');
    s.panBtn.setAttribute('aria-pressed', 'false');
    group(view, tr('rsViewScale', '画面大小'),
      btn(tr('rsFitWindow', '适应窗口'), '', () => resetZoom(), 'rs-fit'),
      s.zoomOut, s.zoomValue, s.zoomIn,
      ...[1.5, 2, 3].map(value => btn(value * 100 + '%', '', () => setViewScale(value), 'rs-scale-preset')));
    view.appendChild(el('p', 'rs-panel-note', tr('rsScaleHint', '倍率以适应窗口为 100%；放大后可拖动画面查看其他位置。')));
    s.boxBtn.textContent = tr('rsBoxZoomLabel', '框选清晰化');
    group(view, tr('rsViewNavigate', '查看位置'), s.panBtn, s.boxBtn);
    group(tools, tr('rsSessionTools', '连接与画面'), s.streamBtn, s.pauseBtn, s.wakeBtn);
    group(tools, tr('rsInputTools', '远端操作'), s.rightBtn, releaseBtn);
    if (global.MultiCCChatAnnotator) group(tools, tr('rsAssistTools', '协作'),
      btn('✎ ' + tr('rsAnnotate', '标注'), tr('rsAnnotateTitle', '冻结画面后标注'), annotate, 'rs-annotate'));
    tools.appendChild(s.hint);
    s.fullscreenBtn = btn(tr('rsFullscreen', '全屏'), '', () => { void toggleFullscreen(); }, 'rs-fullscreen');
    s.fullscreenBtn.hidden = embedded || !ov.requestFullscreen;
    s.onFullscreen = () => {
      if (!s) return;
      s.input?.releaseAll();
      s.fullscreenBtn.textContent = document.fullscreenElement === ov ? tr('rsExitFullscreen', '退出全屏') : tr('rsFullscreen', '全屏');
      s.fullscreenBtn.setAttribute('aria-pressed', String(document.fullscreenElement === ov));
      clampPan(); applyZoom();
    };
    document.addEventListener('fullscreenchange', s.onFullscreen);
    s.peek = btn(tr('rsShowToolbar', '展开工具栏'), '', () => { setToolbarHidden(false); s.toolsBtn.focus(); }, 'rs-toolbar-peek');
    s.peek.hidden = true;
    s.skydiveBtn = btn('🎙️ ' + tr('rsSkydive', '共驾'), tr('rsSkydiveTitle', '开启 Skydive 实时语音共驾'), () => { global.MultiCCSkydive?.open(); }, 'rs-skydive');
    head.append(title, statusEl, s.modeBtn, s.viewBtn, s.keyboardBtn, s.toolsBtn, s.skydiveBtn,
      s.fullscreenBtn, s.unhalt,
      btn('⌃', tr('rsHideToolbar', '收起工具栏'), () => { setToolbarHidden(true); s.peek.focus(); }, 'rs-toolbar-hide'),
      btn('✕', tr('rsClose', '关闭'), close, 'rs-close'), view, tools);
    s.keybar.prepend(el('span', 'rs-tool-label', tr('rsKeyboardHint', '文字与快捷键 · 收起时释放按住的键')));
    s.keybar.appendChild(btn('✕', tr('rsCloseKeyboard', '收起键盘'), () => { setPanel(null); s.keyboardBtn.focus(); }));
    s.onLocalKey = ev => {
      if (ev.key !== 'Escape' || !s || (!s.panel && !s.panOn && !s.boxSelOn)) return;
      ev.preventDefault(); ev.stopImmediatePropagation();
      if (s.panel) { setPanel(null); s.toolsBtn.focus(); }
      setPanMode(false);
      if (s.boxSelOn) setBoxSel(false);
    };
    document.addEventListener('keydown', s.onLocalKey, true);
    ov.addEventListener('pointerdown', ev => {
      if (s?.panel && s.panel !== 'keyboard' && s.stage.contains(ev.target) && !ev.target.closest('.rs-zoombadge, .rs-wheel')) {
        setPanel(null); ev.preventDefault(); ev.stopImmediatePropagation();
      }
    }, true);

    s.panSurface = el('div', 'rs-pan-surface');
    s.panSurface.hidden = true;
    s.panNotice = btn(tr('rsPanActive', '正在移动画面 · 点此恢复远端操作'), '', () => setPanMode(false), 'rs-pan-notice');
    s.panNotice.hidden = true;
    const surface = s.panSurface;
    surface.addEventListener('pointerdown', ev => {
      ev.preventDefault();
      if (s.panDrag || ev.button !== 0) return;
      s.panDrag = { id: ev.pointerId, x: ev.clientX, y: ev.clientY };
      surface.setPointerCapture(ev.pointerId);
    });
    surface.addEventListener('pointermove', ev => {
      const drag = s.panDrag;
      if (!drag || drag.id !== ev.pointerId) return;
      zoom.tx += ev.clientX - drag.x; zoom.ty += ev.clientY - drag.y;
      drag.x = ev.clientX; drag.y = ev.clientY;
      clampPan(); applyZoom();
    });
    for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) surface.addEventListener(type, ev => {
      if (s?.panDrag?.id === ev.pointerId) s.panDrag = null;
    });
    surface.addEventListener('wheel', ev => {
      ev.preventDefault(); zoom.tx -= ev.deltaX; zoom.ty -= ev.deltaY; clampPan(); applyZoom();
    }, { passive: false });
    s.stage.append(surface, s.panNotice);
    applyZoom();
  }

  // 修饰键芯片状态：一次性 = on，锁定 = lock（CSS 两种样式）。
  function paintChips() {
    if (!s || !s.chips) return;
    for (const [name, chip] of s.chips) {
      const state = s.input ? s.input.chipState(name) : 'off';
      chip.classList.toggle('on', state === 'once');
      chip.classList.toggle('lock', state === 'lock');
      chip.dataset.state = state;
      chip.setAttribute('aria-pressed', state === 'off' ? 'false' : 'true');
      if (name === 'cmd') chip.textContent = ctrlMod() ? 'Ctrl' : '⌘';
    }
  }

  async function annotate() {
    const annotator = global.MultiCCChatAnnotator;
    if (!annotator || s.regionLoading) return;
    const current = s;
    s.input?.releaseAll();
    status(tr('rsSnapping', '正在冻结画面…'));
    try {
      // 标注器挂在 body 下，必须先退出远控的 fullscreen top layer 才可见。
      if (document.fullscreenElement === ov) await document.exitFullscreen();
      if (s !== current) return;
      setPanel(null);
      const res = await fetch(tok('/api/remote-screen/snapshot'), { method: 'POST',
        headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(s.viewRegion || {}) });
      const data = await res.json().catch(() => ({}));
      if (s !== current) return;
      if (!res.ok || !data.url) { status(errText(data), true); return; }
      annotator.open(data.url, tr('rsTitle', '本机屏幕'));
      clearTimeout(s.resumeTimer);
      // 流畅模式下流还在跑，标注器关了不需要重新起轮询。
      if (!s.rfb) s.resumeTimer = setTimeout(loop, 600);
    } catch (error) {
      if (s === current) status(String(error.message || error), true);
    }
  }

  async function open() {
    if (ov) return;
    ov = el(embedded ? 'dialog' : 'div', 'rs-overlay');
    const head = el('div', 'rs-head');
    const title = el('span', 'rs-title', '🖥 ' + (global.MultiCCMachineScope?.name || tr('rsTitle', '本机屏幕')));
    const statusEl = el('span', 'rs-status');
    s = { control: false, paused: false, closed: false, boxSelOn: false, region: null, viewRegion: null, regionEpoch: 0, regionLoading: false, screenW: 0, screenH: 0, status: statusEl, errAt: 0, haltTimer: 0, permTimer: 0, kind: 'http', chips: [], cursorPt: null };
    s.modeBtn = btn('', tr('rsModeTitle', '切换只看 / 可操作'), () => setControl(!s.control));
    s.rightBtn = btn(tr('rsRightClick', '右键'), tr('rsRightClickHint', '下一次点击按右键发送（触屏用）'), () => {
      s.rightOnce = !s.rightOnce;
      s.rightBtn.classList.toggle('on', s.rightOnce);
      setPanel(null);
    }, 'rs-right-click');
    s.boxBtn = btn('⛶', tr('rsBoxZoomTitle', '圈选一块区域局部放大'), () => setBoxSel(!s.boxSelOn));
    s.streamBtn = btn('', tr('rsStreamTitle', '切换画面模式：高清（H.264，省流量更清晰）/ 流畅（兼容模式，本地画光标）'), () => { void switchStream(); });
    const pauseBtn = btn('⏸ ' + tr('rsPause', '暂停'), '', async () => {
      s.paused = !s.paused;
      pauseBtn.textContent = s.paused ? '▶ ' + tr('rsResume', '继续') : '⏸ ' + tr('rsPause', '暂停');
      if (s.paused) {
        if (s.rfb) {
          s.input?.releaseAll();
          s.rfbIntent = true;
          try { s.rfb.disconnect(); } catch {}
          // 断流后取一帧 JPEG，让画面停在当前状态，而不是流式之前那张旧图。
          await sleep(150);
          try {
            const res = await fetch(tok('/api/remote-screen/frame'), { cache: 'no-store' });
            if (res.ok && s) {
              const url = URL.createObjectURL(await res.blob());
              await new Promise(r2 => { s.img.onload = s.img.onerror = r2; s.img.src = url; });
              if (s.lastUrl) URL.revokeObjectURL(s.lastUrl);
              s.lastUrl = url;
              status(tr('rsPause', '暂停'));
            }
          } catch {}
        }
      } else if (s.region || !(await startRfb())) loop();
    });
    s.pauseBtn = pauseBtn;
    s.wakeBtn = btn('唤起屏幕', '需先开启自动解锁', wakeScreen, 'primary');
    s.wakeBtn.disabled = true;
    s.wakeHint = el('span', 'rs-wake-hint');
    s.unhalt = btn(tr('rsUnhalt', '解除急停'), tr('rsUnhaltTitle', '本机用户按过 Esc：确认可以继续后再解除'), () => input({ op: 'resume' }), 'warn');
    s.unhalt.hidden = true;
    const releaseBtn = btn(tr('rsRelease', '交还'), tr('rsReleaseTitle', '释放操作租约，让其它会话的 agent 立刻可以操作电脑'), async () => {
      const current = s, adapter = adapterFor();
      setControl(false); setPanel(null);
      await adapter?.flush?.();
      if (s === current) void input({ op: 'release' });
    }, 'rs-release');
    updateStreamBtn();
    const stage = el('div', 'rs-stage');
    s.stage = stage;
    // 缩放内层：img 与流畅模式画布都挂在这里，双指捏合只动它的 transform。
    // CSS transform 对 rect 归一化换算是透明的（视觉框与坐标同比缩放），
    // 所以 toScreen / noVNC 的坐标计算一个字都不用改。
    s.zoomer = el('div', 'rs-zoom');
    s.img = el('img', 'rs-img');
    s.img.alt = '';
    s.img.draggable = false;
    s.zoomer.appendChild(s.img);
    stage.appendChild(s.zoomer);
    s.zoomBadge = btn('1×', tr('rsZoomReset', '复位缩放'), () => resetZoom(), 'rs-zoombadge');
    s.zoomBadge.hidden = true;
    stage.appendChild(s.zoomBadge);
    // 框选放大时画的矩形（zoomer 之外、不随缩放移动）
    s.boxRect = el('div', 'rs-boxrect');
    s.boxRect.hidden = true;
    stage.appendChild(s.boxRect);
    s.wheel = buildWheel();
    stage.appendChild(s.wheel);
    if (typeof ResizeObserver === 'function') {
      s.wheelRO = new ResizeObserver(() => { s?.input?.releaseAll(); clampPan(); applyZoom(); placeWheel(); });
      s.wheelRO.observe(stage);
    }
    resetZoom();
    s.permBar = el('div', 'rs-permbar');
    s.permBar.hidden = true;
    s.hint = el('div', 'rs-hint');
    s.keybar = el('div', 'rs-keybar');
    // 修饰键芯片：流式模式发真 KeyEvent，兼容模式把它们塞进 HTTP 的 mods。
    const mods = el('div', 'rs-mods');
    for (const [name, symbol, titleKey, titleFallback] of CHIPS) {
      const chip = btn(symbol, tr(titleKey, titleFallback), () => { s.input?.chipTap(name); paintChips(); }, 'rs-key rs-mod');
      chip.dataset.mod = name;
      chip.setAttribute('aria-pressed', 'false');
      s.chips.push([name, chip]);
      mods.appendChild(chip);
    }
    s.keybar.appendChild(mods);
    const text = el('input', 'rs-text');
    text.placeholder = tr('rsTypePlaceholder', '输入文字，发送到本机当前焦点…');
    const send = () => {
      const value = text.value;
      if (!value || !s?.input) return;
      if (s.input.sendText(value)) text.value = '';
    };
    text.addEventListener('keydown', ev => { if (ev.key === 'Enter' && !ev.isComposing) { ev.preventDefault(); send(); } });
    s.keybar.append(text, btn(tr('rsSend', '发送'), '', send, 'primary'));
    for (const [label, keys] of keyRow()) s.keybar.appendChild(btn(label, keys, () => s.input?.pressKeys(keys), 'rs-key'));

    // 输入层：触屏 / 鼠标 / 滚轮 / 键盘只有这一份实现，三种画面模式只换 adapter。
    s.input = global.MultiCCRemoteInput && global.MultiCCRemoteInput.create({
      stage,
      modifier: () => (ctrlMod() ? 'ctrl' : 'cmd'),
      control: () => !!(s && s.control),
      blocked: () => !!(s && (s.regionLoading || s.panOn)),
      keyboardBlocked: () => s?.panel === 'view' || s?.panel === 'tools',
      disabled: () => !s || s.closed,
      adapter: adapterFor,
      rightOnce: peekRightOnce,
      onRightUsed: takeRightOnce,
      zoom: () => zoom,
      setZoom: (scale, tx, ty) => { zoom.scale = scale; zoom.tx = tx; zoom.ty = ty; clampPan(); applyZoom(); },
      panBy: (dx, dy) => { zoom.tx += dx; zoom.ty += dy; clampPan(); applyZoom(); },
      stageRect: () => stage.getBoundingClientRect(),
      boxSelecting: () => !!(s && s.boxSelOn),
      onBoxStart: (cx, cy) => boxBegin(cx, cy),
      onBoxMove: (cx, cy) => paintBoxRect(s.boxFrom ? s.boxFrom.x : cx, s.boxFrom ? s.boxFrom.y : cy, cx, cy),
      onBoxEnd: (x0, y0, x1, y1) => boxFinish(x0, y0, x1, y1),
      onBoxCancel: () => boxCancel(),
      onPoint: pt => { if (s) s.cursorPt = pt; },
      onTap: (cx, cy) => ripple(cx, cy),
      onChips: paintChips,
    });
    buildTools(head, title, statusEl, releaseBtn);
    ov.append(head, s.peek, s.wakeHint, s.permBar, stage, s.keybar);
    void refreshWake();
    const current = s;
    s.wakeTimer = setInterval(() => { void refreshWake(current); }, 5000);
    document.body.appendChild(ov);
    if (embedded) {
      ov.setAttribute('aria-label', title.textContent);
      ov.oncancel = event => { event.preventDefault(); close(); };
      ov.onclose = () => { if (s === current) close(); };
      ov.showModal();
    }
    setControl(false);
    // 深链接（#rs=control）可能跑在 installButton 之前，这里再确认一次能力：本机 agent
    // 还做不了就摆明说，不去连一连不上的 agent、也不去问唤醒状态。
    await loadCaps();
    if (s !== current || current.closed) return;
    if (unsupported()) {
      s.wakeBtn.hidden = true;
      s.keybar.hidden = true;
      status(errText({ error: 'platform-unsupported' }), true);
      return;
    }
    statusEl.textContent = tr('rsConnecting', '正在取第一帧…');
    // 先过权限门（缺授权时引导，齐了或查不到再开始出帧）。
    await permissionGate(() => { void startRfb().then(ok => { if (!ok && s === current) loop(); }); });
  }

  function close() {
    if (!ov) return;
    const wasControl = s && s.control;
    if (s) {
      s.closed = true;
      // 先放掉所有按住的按钮 / 键，再拆 DOM 与连接（输入层要靠 s 里的 adapter 发包）。
      s.input?.dispose();
      document.removeEventListener('fullscreenchange', s.onFullscreen);
      document.removeEventListener('keydown', s.onLocalKey, true);
      clearTimeout(s.resumeTimer);
      clearInterval(s.haltTimer);
      clearInterval(s.permTimer);
      clearInterval(s.wakeTimer);
      s.wheelRO?.disconnect();
      if (s.rfb) { s.rfbIntent = true; try { s.rfb.disconnect(); } catch {} }
      if (s.lastUrl) URL.revokeObjectURL(s.lastUrl);
    }
    if (document.fullscreenElement === ov) void document.exitFullscreen().catch(() => {});
    s = null;
    if (embedded && ov.open) ov.close();
    ov.remove();
    ov = null;
    // 关掉浮层即交还租约，不让 agent 再等 120 秒。
    if (wasControl) void fetch(tok('/api/remote-screen/input'), { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ op: 'release' }) }).catch(() => {});
  }

  function bindScreenButton(button) {
    button.addEventListener('click', open);
    button.hidden = false;
    // 只有明确不支持才收起入口。探测失败时仍允许用户点开重试。
    void loadCaps().then(() => { if (unsupported()) button.remove(); });
  }

  function installButton() {
    if (embedded) {
      const button = document.getElementById('air-remote-screen');
      if (button && global.MultiCCRemoteInput) bindScreenButton(button);
      return;
    }
    if (document.getElementById('remote-screen-btn')) return;
    const anchor = document.getElementById('notify-btn');
    if (!anchor) return;
    const b = document.createElement('button');
    b.id = 'remote-screen-btn';
    b.className = 'hdr-btn';
    b.type = 'button';
    b.dataset.hdrIcon = '🖥';
    b.textContent = tr('rsButton', '屏幕');
    b.title = tr('rsButtonTitle', '实时查看本机屏幕：可标注对话，也可远程操作');
    anchor.before(b);
    bindScreenButton(b);
  }

  global.MultiCCRemoteScreen = Object.freeze({ open, close, openMode });
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', installButton);
  else installButton();
  if (embedded) return; // Air never auto-opens the screen via #rs=.

  // ── 直达链接（multicc-human-assist 求助通道的承接）──
  // agent 在聊天消息里发 `#rs=control`（hash 链接：不动 query、不重载，
  // 本任务聊天页里点开即达，无需知道 task id），或跨设备场景发完整
  // /chat.html?air=1&task=<id>&rs=1|control。两种都自动展开屏幕浮层；
  // rs=control 同时进入可操作模式（AI 解决不了、需要人上手时用）。
  // 一次性参数：触发后立刻从地址栏移除，刷新 / 重复点击不再自动弹出。
  // 消息里**点中**的远控链接不走这里（`<base href="/">` 会把纯 fragment 解析到站点
  // 根）：两条路共用一个 openMode，见 chat-remote-links.js。
  function openMode(want) {
    if (!ov) {
      void open(); // open 的同步段先建好 s，再切操作模式
      if (want === 'control' && s) setControl(true);
      return true;
    }
    if (want === 'control' && s) setControl(true);
    return true;
  }
  function readRsParam() {
    try {
      const q = new URLSearchParams(location.search).get('rs');
      if (q === '1' || q === 'control') return { want: q, where: 'search' };
      const h = new URLSearchParams(location.hash.replace(/^#/, ''));
      if (h.get('rs') === '1' || h.get('rs') === 'control') return { want: h.get('rs'), where: 'hash' };
    } catch {}
    return null;
  }
  function consumeRsParam() {
    const got = readRsParam();
    if (!got) return;
    try {
      const url = new URL(location.href);
      if (got.where === 'search') url.searchParams.delete('rs');
      else url.hash = '';
      history.replaceState(null, '', url);
    } catch {}
    openMode(got.want);
  }
  function bootDirectLink() {
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', consumeRsParam);
    else consumeRsParam();
    // 聊天页是 SPA：hash 链接只改 # 后面，必须监听 hashchange 才能触发。
    window.addEventListener('hashchange', consumeRsParam);
  }
  bootDirectLink();
})(typeof window !== 'undefined' ? window : globalThis);
