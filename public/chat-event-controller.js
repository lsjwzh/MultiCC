(function attachMultiCCChatEventController(global) {
  'use strict';

  // 数字格式的唯一来源（shared/format.js，页面里先于本文件加载）。Node 侧的沙箱里
  // 没有页面全局，也没有 require，所以三种取法都留着 —— 测试要么注入
  // MultiCCFormat，要么让它落到 require 上。
  const FMT = (typeof window !== 'undefined' && window.MultiCCFormat)
    || (typeof globalThis !== 'undefined' && globalThis.MultiCCFormat)
    || (typeof require === 'function' ? require('./shared/format.js') : null);

  function isRecoverableCodexReconnectErrorText(text) {
    const value = String(text || '').trim();
    // 前缀是车道的展示名（turn-engine 用 `${label} 出错：…` 拼），而 2026-09-24 给
    // 两条车道改了名：这条文本来自一次性车道，它的 label 现在是 "Codex Exec"（原来
    // 是 "Codex"）。三种拼法都收：新名、旧名，以及 turn-engine / finalize-host 里
    // 硬编码的 "Codex 出错："。只认一种拼法的话，一次瞬时重连会被当成真错误弹给用户。
    const prefix = /^(?:Codex|Codex Exp|Codex Exec) 出错：Reconnecting\.\.\.\s*\d+\/\d+/i;
    if (!prefix.test(value)) return false;
    if (/^(?:Codex|Codex Exp|Codex Exec) 出错：Reconnecting\.\.\.\s*\d+\/\d+\s*$/i.test(value)) return true;
    return /\(.*(?:stream disconnected before completion|response\.completed).*\)\s*$/i.test(value);
  }

  function isCodexCli(cli) {
    return cli === 'codex' || cli === 'codex-exp';
  }

  // 内置官方供应商的名字是服务端数据（'Codex 官方'），展示时按身份翻译。
  function displayProviderName(value) {
    const api = global && global.MultiCCProviderCatalog;
    return api && api.providerDisplayName
      ? api.providerDisplayName(value || '') : (value || '');
  }

  // 下面三张表存的是目录键，不是文案：心跳和准入进度都是界面 chrome，字样必须
  // 跟着 t() 走（服务端只发 phase / toolKind 这类枚举，语言由这里决定）。
  const PROGRESS_PHASES = Object.freeze({
    starting: 'progressPhaseStarting',
    thinking: 'progressPhaseThinking',
    tool: 'progressPhaseTool',
    recovering: 'progressPhaseRecovering',
    finalizing: 'progressPhaseFinalizing',
  });
  const PROGRESS_TOOLS = Object.freeze({
    subagent: 'progressToolSubagent',
    monitor: 'progressToolMonitor',
    process: 'progressToolProcess',
    filesystem: 'progressToolFilesystem',
    search: 'progressToolSearch',
    network: 'progressToolNetwork',
  });
  const ATTEMPT_OWNED_EVENT_TYPES = Object.freeze({
    part_delta: true,
    stream_event: true,
    assistant: true,
    user: true,
    result: true,
    reasoning: true,
    turn_progress: true,
    api_error_policy: true,
    provider_token_stats: true,
    rate_limit_event: true,
    provider_transport_metrics: true,
  });
  const TERMINAL_PROVIDER_ROUTE_PHASES = Object.freeze({
    failed: true,
    succeeded: true,
    released: true,
  });
  // 这几个键 App 端也用（admission_notes.dart），两边别各写一份文案。
  const ADMISSION_PROGRESS_LABELS = Object.freeze({
    waiting: 'admissionMemoryWaiting',
    ready: 'admissionMemoryReady',
    memory_distill_failed: 'admissionMemoryFailed',
    memory_distill_skipped: 'admissionMemorySkipped',
    starting: 'admissionStarting',
    processing: 'admissionProcessing',
  });

  function admissionDetail(value) {
    if (typeof value !== 'string') return '';
    return value.replace(/[\r\n\t]+/g, ' ').replace(/\s+/g, ' ').trim().slice(0, 240);
  }

  function visibleProviderModel(value) {
    if (typeof value !== 'string') return '';
    const model = value.trim();
    if (!model || model === '_default_' || model.length > 256
        || /[\u0000-\u001f\u007f]/.test(model)) return '';
    return model;
  }

  // The translator is an argument rather than a host lookup: this is called from
  // the danmaku path and from the unit tests, and neither owns the page global.
  function formatProgressHeartbeat(message, translate) {
    const tr = typeof translate === 'function' ? translate : (key => key);
    const source = message && typeof message === 'object' ? message : {};
    const phase = tr(PROGRESS_PHASES[source.heartbeatPhase] || 'progressPhaseRunning');
    // 一段测出来的时间走全站唯一那份（shared/format.js）。原来这里把秒以下抹掉、
    // 又把零秒说成「0s」—— 一个 900ms 的工具调用会被记成 0。
    const elapsed = FMT.formatDuration(Number(source.elapsedMs) || 0);
    const tool = source.toolKind ? tr(PROGRESS_TOOLS[source.toolKind] || '') : '';
    return [phase, elapsed, tool].filter(Boolean).join(' · ');
  }

  // Difficulty routing note: the one line a chat shows for "Jev judged this
  // message, so this line/model answers it". Built from the provider_auto_route
  // `selected` event alone; '' means there is nothing worth saying.
  const AUTO_ROUTE_WHY = Object.freeze({
    jev_key_missing: 'autoRouteWhyKey',
    jev_timeout: 'autoRouteWhyTimeout',
    jev_http_401: 'autoRouteWhyAuth',
    jev_http_403: 'autoRouteWhyAuth',
    jev_network: 'autoRouteWhyNetwork',
    jev_not_prepared: 'autoRouteWhyNotJudged',
  });
  const AUTO_ROUTE_ACTION = Object.freeze({
    strong: 'autoRouteUseStrong', weak: 'autoRouteUseWeak', priority: 'autoRouteUsePriority',
  });
  const AUTO_ROUTE_SMART_TIER = Object.freeze({
    simple: 'autoRouteTierSimple',
    standard: 'autoRouteTierStandard',
    complex: 'autoRouteTierComplex',
    frontier: 'autoRouteTierFrontier',
  });
  const AUTO_ROUTE_SMART_FALLBACK = Object.freeze({
    aux_timeout: 'autoRouteFallbackTimeout',
    aux_unconfigured: 'autoRouteFallbackUnconfigured',
  });

  function sanitizeAutoRouteText(value, maxLen) {
    if (typeof value !== 'string') return '';
    const cleaned = value.replace(/[\u0000-\u001f\u007f]+/g, ' ').replace(/\s+/g, ' ').trim();
    if (!cleaned) return '';
    const chars = Array.from(cleaned);
    return chars.length > maxLen ? chars.slice(0, maxLen).join('') : cleaned;
  }

  function visibleEvaluatorModel(value) {
    if (typeof value !== 'string') return '';
    const model = value.trim();
    if (!model || model === '_default_' || model.length > 128
        || /[\u0000-\u001f\u007f]/.test(model)) return '';
    return model;
  }

  function formatAutoRouteNote(event, translate) {
    const tr = typeof translate === 'function' ? translate : (key => key);
    const routing = event && event.routing;
    const isSelected = event && event.routePhase === 'selected';
    const isSwitched = event && event.routePhase === 'switched';
    if (!routing || typeof routing !== 'object' || (!isSelected && !isSwitched) || !event.providerName) return '';
    const tierName = (index, count) => {
      if (!Number.isInteger(index) || !Number.isInteger(count) || count < 2) return '';
      if (count > 3) return tr('autoRouteTierNth', { n: index + 1, count });
      if (index === 0) return tr('autoRouteTierSimple');
      return tr(index >= count - 1 ? 'autoRouteTierComplex' : 'autoRouteTierMedium');
    };
    const name = displayProviderName(event.providerName);
    const model = visibleProviderModel(event.model);
    let target = model ? tr('autoRouteTarget', { name, model }) : name;
    const preferred = tierName(routing.tierIndex, routing.tierCount);
    // Every line of the judged tier was out of quota or already tried.
    if (preferred && event.tier && event.preferredTier && event.tier !== event.preferredTier) {
      target += tr('autoRouteTierBusy', { tier: preferred });
    }
    if (routing.source === 'jev') {
      if (!isSelected) return '';
      if (!preferred) return '';
      const raised = routing.code && routing.code !== 'jev_choice' ? tr('autoRouteRaised') : '';
      const seconds = Number(routing.latencyMs) > 0
        ? tr('autoRouteLatency', { sec: (Number(routing.latencyMs) / 1000).toFixed(1) }) : '';
      return tr('autoRouteDecided', { tier: preferred + raised, target }) + seconds;
    }
    if (routing.source === 'fallback') {
      if (!isSelected) return '';
      const code = String(routing.code || '');
      const whyKey = AUTO_ROUTE_WHY[code] || (/^jev_http_\d+$/.test(code) ? 'autoRouteWhyHttp' : 'autoRouteWhyOther');
      const reason = tr(whyKey, { status: code.slice('jev_http_'.length) });
      const action = tr(AUTO_ROUTE_ACTION[routing.onUnknown] || AUTO_ROUTE_ACTION.strong);
      return tr('autoRouteFallback', { reason, action, target });
    }
    if (routing.source === 'smart_switch' || isSwitched) {
      const evalReason = sanitizeAutoRouteText(routing.evalReason, 60);
      let reason = evalReason;
      if (!reason) {
        const prev = sanitizeAutoRouteText(displayProviderName(routing.prevProviderName), 60);
        reason = prev ? tr('autoRouteReasonFailoverFrom', { prev }) : tr('autoRouteReasonFailover');
      }
      return tr('autoRouteSmartSwitch', { reason, target });
    }
    if (routing.source === 'smart_cached') {
      return tr('autoRouteSmartCached', { target });
    }
    if (routing.source === 'smart') {
      const rawTier = typeof routing.tier === 'string' && routing.tier.trim()
        ? routing.tier.trim().toLowerCase()
        : (typeof event.tier === 'string' ? event.tier.trim().toLowerCase() : '');
      const tierKey = AUTO_ROUTE_SMART_TIER[rawTier];
      const tier = tierKey
        ? tr(tierKey)
        : (sanitizeAutoRouteText(routing.tierLabel, 60) || tr('autoRouteTierStandard'));
      let reason = sanitizeAutoRouteText(routing.evalReason, 60);
      if (!reason) {
        const fallbackCode = typeof routing.fallbackReason === 'string' ? routing.fallbackReason.trim() : '';
        if (routing.evaluatorSource === 'local_fallback' && fallbackCode) {
          const detail = tr(AUTO_ROUTE_SMART_FALLBACK[fallbackCode] || 'autoRouteFallbackError');
          reason = tr('autoRouteReasonLocalFallback', { detail });
        } else {
          reason = tr('autoRouteReasonLocal');
        }
      }
      const judge = visibleEvaluatorModel(routing.evaluatorModel);
      if (judge) {
        return tr('autoRouteSmartDecidedWithJudge', { tier, reason, judge, target });
      }
      return tr('autoRouteSmartDecided', { tier, reason, target });
    }
    return '';
  }

  function taskAwareCompletionVoice(message, fallback) {
    const source = message && typeof message === 'object' ? message : {};
    const code = String(source.taskShortCode || '').trim();
    const goal = String(source.taskGoal || '').trim();
    const identity = [code, goal].filter(Boolean).join('，');
    if (identity) return `${identity}，${fallback}`;
    const serverVoice = typeof source.voiceMessage === 'string' ? source.voiceMessage.trim() : '';
    return serverVoice || fallback;
  }

  function createEventController(options) {
    const opts = options || {};
    const state = opts.state || {};
    const host = opts.host || {};
    const liveUi = opts.liveUi;
    const historyStore = opts.historyStore;
    const historyView = opts.historyView;
    const turnLifecycleApi = global.MultiCCChatTurnLifecycle
      || (typeof require === 'function' ? require('./chat-turn-lifecycle.js') : null);
    const hasSharedLifecycle = !!opts.turnLifecycle;
    const turnLifecycle = opts.turnLifecycle
      || (turnLifecycleApi ? turnLifecycleApi.createTurnLifecycle({
        isStreaming: state.isStreaming === true,
        pendingCancel: state.pendingCancel === true,
      }) : null);

    function runTurnTransition(transitionFn) {
      if (!turnLifecycle) return null;
      if (!hasSharedLifecycle) {
        turnLifecycle.syncExternal({
          isStreaming: state.isStreaming === true,
          pendingCancel: state.pendingCancel === true,
        });
      }
      const result = transitionFn(turnLifecycle);
      if (!hasSharedLifecycle) {
        state.isStreaming = result.state.isStreaming;
        state.pendingCancel = result.state.pendingCancel;
      }
      host.onTurnStateChange?.(result.state);
      return result;
    }

    function applyLifecycleUi(result) {
      if (!result) return;
      const { effects } = result;
      if (effects.thinking === 'show') {
        const key = effects.thinkingLabel && ADMISSION_PROGRESS_LABELS[effects.thinkingLabel];
        liveUi.showThinking(key ? tr(key) : undefined);
      } else if (effects.thinking === 'hide') {
        liveUi.hideThinking();
      }
      if (effects.title === 'start') host.startTitleAnimation?.();
      else if (effects.title === 'stop') host.stopTitleAnimation?.();
      if (effects.updateUI) host.updateUI?.();
    }
    let generation = 0;
    let activeProgressTurnId = null;
    let providerRouteProtocolVersion = 0;
    let activeProviderRoute = null;
    let providerRouteHighWater = null;
    let providerRouteTerminal = false;
    let activeProviderModelRoute = null;
    let activeProviderModelSource = '';
    const pendingAdmissionIds = new Set();
    let queueSnapshot = null;
    let queuedClientIds = new Set();
    // The "Jev is judging…" line of the message being admitted; the turn's
    // selected route rewrites it in place into the verdict.
    let autoRouteNoteEl = null;
    // Transient `writer_stop_unverified` notice: deduped in place and removed
    // automatically once background self-heal settles (`stream_end`) or a new
    // turn starts streaming.
    let writerFenceErrorEl = null;
    function clearWriterFenceError() {
      if (!writerFenceErrorEl) return;
      const el = writerFenceErrorEl;
      writerFenceErrorEl = null;
      el.remove?.();
    }
    // Every label this controller paints is chrome, so it goes through the
    // page's t() (i18n.js). The host owns the page; a Node caller without one
    // gets the key back, which is what the unit tests assert against.
    const tr = (key, params) => (typeof host.translate === 'function' ? host.translate(key, params) : key);

    // host.cliMeta is keyed by canonical lane id only; a persisted record can
    // still name a retired alias (codex-exp), so fold it before the lookup.
    const canonicalCli = id => {
      const api = global && global.MultiCCProviderCatalog;
      return api && api.cliCanonical ? api.cliCanonical(id) : id;
    };
    const cliLabel = id => host.cliMeta?.[canonicalCli(id)]?.label || id;

    function resetProviderRouteGate() {
      providerRouteProtocolVersion = 0;
      activeProviderRoute = null;
      providerRouteHighWater = null;
      providerRouteTerminal = false;
      activeProviderModelRoute = null;
      activeProviderModelSource = '';
      state.providerRouteProtocolVersion = 0;
      state.activeProviderRoute = null;
      state.providerRouteHighWater = null;
    }
    function beginGeneration() { generation += 1; writerFenceErrorEl = null; resetProviderRouteGate(); return generation; }
    function invalidateGeneration() { generation += 1; writerFenceErrorEl = null; resetProviderRouteGate(); return generation; }
    // Dead-socket defense: a user_input_resolved broadcast sent while we were
    // disconnected is lost, so drop the stale card — the server's connect-time
    // replay re-delivers the authoritative state (required or resolved).
    function dropStaleUserInput() {
      const id = host.getUserInputRequestId?.();
      if (id) host.consumeUserInputRequestId?.(id);
    }
    function isOwned(expectedGeneration) {
      return Number.isInteger(expectedGeneration) && expectedGeneration === generation;
    }

    function providerRouteIdentity(message) {
      const source = message && typeof message === 'object' ? message : {};
      const routeField = (value) => {
        if (typeof value !== 'string') return '';
        const text = value.trim();
        return text && text.length <= 256 && !/[\u0000-\u001f\u007f]/.test(text) ? text : '';
      };
      const routeGeneration = source.routeGeneration;
      const identity = {
        providerRouteScope: routeField(source.providerRouteScope),
        runtimeEpoch: routeField(source.runtimeEpoch),
        turnId: routeField(source.turnId),
        decisionId: routeField(source.decisionId),
        routeAttemptId: routeField(source.routeAttemptId),
        routeGeneration,
        attemptNo: source.attemptNo,
        providerId: routeField(source.providerId),
        providerRevision: routeField(source.providerRevision),
      };
      if (identity.providerRouteScope !== 'attempt'
          || !Number.isSafeInteger(routeGeneration) || routeGeneration < 1
          || !identity.runtimeEpoch || !identity.turnId
          || !identity.decisionId || !identity.routeAttemptId || !identity.providerId
          || !Number.isSafeInteger(identity.attemptNo) || identity.attemptNo < 1
          || !identity.providerRevision) return null;
      return identity;
    }

    function sameProviderRoute(left, right) {
      return !!(left && right
        && left.providerRouteScope === right.providerRouteScope
        && left.runtimeEpoch === right.runtimeEpoch
        && left.turnId === right.turnId
        && left.decisionId === right.decisionId
        && left.routeAttemptId === right.routeAttemptId
        && left.routeGeneration === right.routeGeneration
        && left.attemptNo === right.attemptNo
        && left.providerId === right.providerId
        && left.providerRevision === right.providerRevision);
    }

    function acceptProviderRouteEvent(message) {
      if (providerRouteProtocolVersion !== 1) return true;
      if (!message || message.version !== 1) return false;
      const next = providerRouteIdentity(message);
      if (!next) return false;
      if (providerRouteHighWater) {
        if (next.runtimeEpoch !== providerRouteHighWater.runtimeEpoch) return false;
        if (next.routeGeneration < providerRouteHighWater.routeGeneration) return false;
        if (next.routeGeneration === providerRouteHighWater.routeGeneration) {
          if (!sameProviderRoute(next, providerRouteHighWater)) return false;
          if (providerRouteTerminal && !TERMINAL_PROVIDER_ROUTE_PHASES[message.routePhase]) return false;
        }
      }
      if (!providerRouteHighWater || next.routeGeneration > providerRouteHighWater.routeGeneration) {
        providerRouteHighWater = Object.freeze(next);
        providerRouteTerminal = false;
      }
      if (TERMINAL_PROVIDER_ROUTE_PHASES[message.routePhase]) providerRouteTerminal = true;
      activeProviderRoute = providerRouteTerminal ? null : providerRouteHighWater;
      state.providerRouteHighWater = providerRouteHighWater;
      state.activeProviderRoute = activeProviderRoute;
      return true;
    }

    function acceptAttemptOwnedEvent(message) {
      if (providerRouteProtocolVersion !== 1) return true;
      const scope = message.providerRouteScope;
      const routeOwnable = ATTEMPT_OWNED_EVENT_TYPES[message.type] || message.type === 'error';
      if (!routeOwnable) return true;
      if (scope === 'host') return !['part_delta', 'stream_event', 'provider_transport_metrics'].includes(message.type);
      if (scope !== 'attempt') return false;
      const identity = providerRouteIdentity(message);
      if (!identity) return false;
      // A reconnected page can advertise v1 before any route event has been
      // seen: the reconnect init carries `providerRoute` only while the attempt
      // is still running. Dropping attributed frames in that window blacked out
      // the whole live turn (the text was persisted and only appeared after a
      // reload). Accept a fully attributed frame until the first route event
      // installs the high-water mark that rejects genuinely stale attempts.
      if (!activeProviderRoute && !providerRouteTerminal) return true;
      return sameProviderRoute(identity, activeProviderRoute);
    }

    function applyProviderRouteModel(message) {
      const route = providerRouteIdentity(message);
      const model = visibleProviderModel(message?.model);
      if (!route) {
        if (message?.model !== undefined) state.activeProviderModel = model;
        return;
      }
      if (!sameProviderRoute(route, activeProviderModelRoute)) {
        activeProviderModelRoute = Object.freeze(route);
        activeProviderModelSource = 'route';
        state.activeProviderModel = model;
      } else if (model && activeProviderModelSource !== 'assistant') {
        state.activeProviderModel = model;
      }
    }

    function applyAssistantProviderModel(message) {
      if (state.sessionProviderSelection?.mode !== 'auto' || providerRouteProtocolVersion !== 1) return;
      const route = providerRouteIdentity(message);
      if (!sameProviderRoute(route, activeProviderRoute)
          || !sameProviderRoute(route, activeProviderModelRoute)) return;
      const model = visibleProviderModel(message?.message?.model);
      if (!model) return;
      activeProviderModelSource = 'assistant';
      if (state.activeProviderModel === model) return;
      state.activeProviderModel = model;
      host.updateProviderBtn?.();
    }

    function debugEvent(message) {
      let summary = message.type;
      if (message.type === 'system') {
        summary += `/${message.subtype || '?'}` + ('is_streaming' in message ? ` is_streaming=${message.is_streaming}` : '');
      } else if (message.type === 'stream_event') summary += `/${message.event?.type || '?'}`;
      else if (message.type === 'assistant') {
        const kinds = (message.message?.content || []).map(block => block.type).join(',');
        if (kinds) summary += ` [${kinds}]`;
      } else if (message.type === 'result') summary += ` cost=${message.total_cost_usd ?? 'null'}`;
      else if (message.type === 'error') summary += ' [redacted]';
      host.debug?.('event', `WS ◀ ${summary}`);
    }

    function finishTurnProgress(kind, key) {
      if (!activeProgressTurnId) return;
      liveUi.pushDanmaku(kind || 'done', tr(key || 'turnProgressDone'), `turn:${activeProgressTurnId}`);
      activeProgressTurnId = null;
    }

    function applySystemInit(message) {
      if (!('is_streaming' in message)) return;
      state.sessionId = message.session_id || message.session || state.sessionId;
      host.refreshNotifyPreference?.();
      if (!host.getSessionName?.() && state.sessionId) host.updateTabIdentity?.(state.sessionId);
      if (message.cwd) host.updateCwdDisplay?.(message.cwd);
      if (message.cliAccounts !== undefined) {
        global.MultiCCChatRateLimit?.setAgyAccountId?.(message.cliAccounts?.agy || '');
      }
      if (message.cli) host.applyCliUi?.(message.cli);
      const parts = [];
      if (state.sessionId) parts.push(`Session: ${state.sessionId.slice(0, 8)}...`);
      if (message.cli) parts.push(message.cli);
      // Auto mode: the session model is only the first candidate's; name the
      // line that actually answered (running route, else the last routed one).
      const initAuto = (message.providerSelection !== undefined
        ? message.providerSelection : state.sessionProviderSelection)?.mode === 'auto';
      const autoLine = initAuto ? (message.providerRoute || message.autoProvider || null) : null;
      const infoModel = visibleProviderModel(autoLine?.model) || message.model;
      if (infoModel) parts.push(infoModel);
      const infoLine = parts.join(' | ');
      if (infoLine && infoLine !== state.lastInitInfoLine) {
        state.lastInitInfoLine = infoLine;
        host.addSystemMsg?.(infoLine);
      }
      if (message.effort !== undefined) {
        state.sessionEffort = message.effort || '';
        state.sessionEffectiveEffort = message.effectiveEffort || state.sessionEffort || 'medium';
      }
      if (message.providerSelection !== undefined) state.sessionProviderSelection = message.providerSelection || null;
      const autoMode = state.sessionProviderSelection?.mode === 'auto';
      if (message.providerId !== undefined) {
        if (autoMode) state.activeProviderId = message.providerRoute ? (message.providerId || '') : (message.autoProvider?.providerId || '');
        else state.sessionProvider = message.providerId || '';
      }
      if (message.providerName !== undefined) {
        if (autoMode) state.activeProviderName = displayProviderName(message.providerRoute ? message.providerName : message.autoProvider?.providerName || '');
        else state.sessionProviderDisplayName = displayProviderName(message.providerName);
      }
      if (message.providerBaseUrl !== undefined) {
        if (autoMode) {
          state.activeProviderBaseUrl = (message.providerRoute || message.autoProvider?.providerId)
            ? (message.providerBaseUrl || '')
            : '';
        } else {
          state.sessionProviderBaseUrl = message.providerBaseUrl || '';
        }
      }
      // 线路 id / 名 / 模型三件套必须同源（上面两处同样的三元）：本轮有在跑的
      // 路由就整份读它，没有才回落到上一轮定稿的 autoProvider。写成 `||` 短路会
      // 在「本轮路由没带 model」时混血 —— 新线路名配上一轮的模型，拼出从未存在
      // 过的组合（Claude 账号 + glm-5.4）。
      if (autoMode) {
        state.activeProviderModel = visibleProviderModel(message.providerRoute
          ? message.providerRoute.model : message.autoProvider?.model);
      }
      if (message.cliStates) state.sessionCliStates = message.cliStates;
      if (message.cliAvailability) state.cliAvailability = message.cliAvailability;
      if (message.agent !== undefined) state.sessionAgent = message.agent || '';
      state.pendingCliHandoff = message.pendingCliHandoff || null;
      if (message.effectiveModel !== undefined) {
        state.sessionEffectiveModel = message.effectiveModel || '';
        if (message.model !== undefined) state.sessionModel = message.model || '';
      }
      if (message.effort !== undefined || message.providerName || message.effectiveModel !== undefined
          || message.providerId !== undefined || message.providerBaseUrl !== undefined
          || message.providerSelection !== undefined
          || message.autoProvider || message.agent !== undefined) {
        host.updateEffortBtn?.();
        host.updateProviderBtn?.();
      }
      global.MultiCCChatRateLimit?.refreshProviderLimit?.(true);
      const initTurn = runTurnTransition(lc => lc.reconcileInit({
        isStreaming: message.is_streaming === true,
        turnId: message.turnId,
      }));
      if (initTurn) {
        const { effects } = initTurn;
        if (effects.sendCancel) host.transportSend?.({ type: 'cancel' });
        if (effects.bubble === 'clear') {
          state.currentMsgEl = null;
          state.currentTextContent = '';
          state.currentToolCards = new Map();
        } else if (effects.bubble === 'finish') {
          finishStreaming();
        }
        if (effects.completedWhileDisconnected) {
          host.addSystemMsg?.('⚠️ Response completed while disconnected. Check history above.');
        }
        applyLifecycleUi(initTurn);
        if (effects.finishTurnProgress) finishTurnProgress(effects.finishTurnProgress, 'turnProgressDone');
      }
      if (message.providerId !== undefined) state.providerId = message.providerId;
      if (message.providerName !== undefined) state.providerName = message.providerName;
      if (message.providerTokenWindows) {
        state.providerTokenWindows = message.providerTokenWindows;
        host.updateContextBar?.();
      }
    }

    // A query boundary closes only its answer bubble. Background work and
    // later injected queries still belong to the same running host turn.
    function handleHeldQueryBoundary(event) {
      const message = event.message;
      if (!message || !message.id || !message.heldResultId) return;
      // A replay for an already committed row must not close a newer bubble.
      const existing = historyView.findById?.(message.id);
      if (existing && existing !== state.currentMsgEl) return;
      handleCommittedMessage(event);
      if (state.currentMsgEl) {
        state.currentTextContent = typeof message.content === 'string' ? message.content : state.currentTextContent;
        if (message.usage) liveUi.attachUsageLine?.(state.currentMsgEl, message.usage, state.roleTokens);
      }
      settleThinkingCards();
      finishStreaming();
      state.lastFinishedText = ''; // Equal text in the next query is still a new answer.
      state.lastFinishedToolIds = null;
      host.updateUI?.();
    }

    function handleResult(message) {
      runTurnTransition(lc => lc.completeTurn({ source: 'result', turnId: message.turnId }));
      state.contextTrace = message.contextTrace && typeof message.contextTrace === 'object'
        ? message.contextTrace
        : null;
      if (message.is_error === true && message.replayFence === 'none') {
        discardAttemptBubble();
      }
      if (!state.currentMsgEl && state.currentTextContent) {
        state.currentMsgEl = createAssistantBubble();
      }
      const resultBubble = state.currentMsgEl;
      // finishStreaming() clears the tool-card registry, so snapshot the
      // measured spans first — the trajectory strip is the turn's tool timing
      // made visible, and it only exists for live turns (replay has no stamps).
      settleThinkingCards();
      const trajTools = Array.from(state.currentToolCards.values())
        .map(t => ({ name: t.name, startedAt: t.startedAt, endedAt: t.endedAt, isError: t.isError }));
      finishStreaming();
      if (message.usage || state.roleTokens.main) liveUi.attachUsageLine(resultBubble, message.usage, state.roleTokens);
      if (resultBubble) {
        const content = resultBubble.querySelector('.msg-content');
        if (content && !content.querySelector('.msg-timing')) {
          const duration = Number.isFinite(message.durationMs)
            ? message.durationMs : (state.turnStartMs ? Date.now() - state.turnStartMs : NaN);
          const timing = liveUi.buildTimingLine({ role: 'assistant', ts: Date.now(), durationMs: duration });
          if (timing) content.appendChild(timing);
        }
        if (content) historyView.renderToolTrajectory?.(content, trajTools,
          Number.isFinite(message.durationMs)
            ? message.durationMs
            : (state.turnStartMs ? Date.now() - state.turnStartMs : undefined),
          message.timeline);
        // 归属行是这条消息的页脚最后一行：result 里的字段和随后落库的同名字段出自
        // 服务端同一次计算，所以流式中的气泡与刷新后的历史逐字一致。
        // result 没带归属（老服务端 / 四项皆空）时，退回流式期间已经显示的那份实时
        // 路由归属：它此刻挂在底部「动态点」那行，点要消失了，得挪回时间行最右端，
        // 不能孤零零留一行。
        const finalAttribution = message.modelAttribution || liveRouteAttribution();
        if (content && finalAttribution) {
          liveUi.attachModelAttribution?.(resultBubble, finalAttribution);
        }
      }
      state.turnStartMs = 0;
      host.stopTitleAnimation?.();
      // total_cost_usd is deliberately dropped: the CLI prices every turn with
      // Anthropic's table even when the request was routed elsewhere, so it is
      // not this session's cost and nothing here can make it into one.
      const durationText = Number.isFinite(message.durationMs)
        ? liveUi.fmtDuration(message.durationMs)
        : (message.duration_ms ? `${message.duration_ms}ms` : '');
      if (durationText || message.num_turns) {
        state.turnMeta = { durationText, turns: message.num_turns || 0 };
      }
      if (message.usage) {
        state.sessionTokens.input += message.usage.input_tokens || 0;
        state.sessionTokens.output += message.usage.output_tokens || 0;
      }
      const isFailedResult = message.is_error === true
        || (Array.isArray(message.errors) ? message.errors.length > 0 : Boolean(message.errors))
        || (typeof message.subtype === 'string' && message.subtype.startsWith('error'));
      if (!isFailedResult) liveUi.clearApiError?.();
      host.updateContextBar?.(message.usage, message.modelUsage);
      host.updateUI?.();
      finishTurnProgress('done', 'turnProgressCompleted');
    }

    function handleHistoryReset(message) {
      host.resetHistoryPagination?.();
      historyView.clearMessages();
      const plan = historyStore.acceptHistory({
        messages: Array.isArray(message.messages) ? message.messages : [],
        hasMore: message.hasMore === true,
      }, []);
      host.applyHistoryPlan?.(plan);
      if ((Number(message.keep) || 0) > 0) {
        if ((Number(message.removedCount) || 0) > 0) {
          host.addSystemMsg?.(host.translate('contextKept', {
            removed: Number(message.removedCount) || 0,
            kept: Number(message.retainedCount) || 0,
          }));
        } else host.addSystemMsg?.(host.translate('contextResetKept'));
      } else host.addSystemMsg?.(host.translate('contextCleared'));
    }

    function reconcileSessionQueue(message) {
      queueSnapshot = message;
      const departingEntry = message.queued === false
        || message.event === 'started'
        || message.event === 'claimed';
      const visibleItems = (Array.isArray(message.items) ? message.items : []).filter(item => {
        if (item?.entryId && (item.entryId === message.active?.entryId
            || (departingEntry && item.entryId === message.entryId))) return false;
        // Durable transcript input already belongs to a started turn. A late
        // queue snapshot must neither delete it nor put it back in the FIFO.
        return !historyView.findByClientMsgId?.(item?.clientMsgId)?.dataset?.msgId;
      });
      queuedClientIds = new Set(visibleItems.map(item => item?.clientMsgId).filter(Boolean));
      let retiredAdmission = false;
      for (const id of queuedClientIds) {
        const node = historyView.findByClientMsgId?.(id);
        if (node && !node.dataset?.msgId) {
          node.remove();
          if (state.lastUserBubble === node) state.lastUserBubble = null;
        }
        if (pendingAdmissionIds.delete(id)) retiredAdmission = true;
      }
      if (retiredAdmission && !pendingAdmissionIds.size && !state.isStreaming) liveUi.hideThinking();
      host.renderSessionQueue?.(visibleItems, {
        state: message.state, freezeReason: message.freezeReason || null,
      });
    }

    function handleCommittedMessage(event) {
      const committed = event && event.message;
      // A user message that settles a wait_for_user_answer prompt carries the
      // prompt's requestId as answeredQuestionId. Treat it as a card-teardown
      // signal — the message-carried backup for the user_input_resolved event,
      // so a window that missed the event (or a fresh tab) still closes the card
      // when the answer message reaches it. consumeUserInputRequestId is
      // idempotent, so the answering window's own copy is a harmless no-op.
      if (committed && committed.answeredQuestionId) {
        host.consumeUserInputRequestId?.(committed.answeredQuestionId);
      }
      if (committed && committed.id && (committed.role || committed.kind === 'unattended_trace')
          && typeof historyView.commitMessage === 'function') {
        const result = historyView.commitMessage(committed, {
          currentElement: state.currentMsgEl,
          lastUserElement: state.lastUserBubble,
          currentText: state.currentTextContent,
        });
        state.currentMsgEl = result.currentElement;
        state.lastUserBubble = result.lastUserElement;
        if (committed.role === 'user' && queueSnapshot) reconcileSessionQueue(queueSnapshot);
        host.maybeScrollToBottom?.();
        return;
      }
      if (event.id && event.role) {
        historyView.tagLatestMessage(event.role, event.id, event.clientMsgId, event);
        if (event.role === 'user' && queueSnapshot) reconcileSessionQueue(queueSnapshot);
      }
    }

    function handleEvent(message, expectedGeneration) {
      if (!message || !isOwned(expectedGeneration)) return false;
      if (message.type === 'system' && message.subtype === 'init'
          && message.providerRouteProtocolVersion === 1) {
        providerRouteProtocolVersion = 1;
        state.providerRouteProtocolVersion = 1;
        const reconnectRoute = providerRouteIdentity(message.providerRoute || message);
        if (reconnectRoute) {
          providerRouteHighWater = Object.freeze(reconnectRoute);
          activeProviderRoute = providerRouteHighWater;
          activeProviderModelRoute = providerRouteHighWater;
          activeProviderModelSource = 'route';
          providerRouteTerminal = false;
          state.providerRouteHighWater = providerRouteHighWater;
          state.activeProviderRoute = activeProviderRoute;
        }
      }
      if (message.type === 'provider_route_event') {
        if (!acceptProviderRouteEvent(message)) return false;
      } else if (!acceptAttemptOwnedEvent(message)) return false;
      debugEvent(message);
      switch (message.type) {
        case 'provider_route_event':
          if (message.routePhase === 'switched'
              || (message.routePhase === 'failed' && message.replayFence === 'none')) {
            discardAttemptBubble();
          }
          if (message.providerId && message.providerId !== state.activeProviderId) {
            state.activeProviderBaseUrl = message.providerBaseUrl || '';
          } else if (message.providerBaseUrl !== undefined) {
            state.activeProviderBaseUrl = message.providerBaseUrl || '';
          }
          if (message.providerId) state.activeProviderId = message.providerId;
          if (message.providerName) state.activeProviderName = displayProviderName(message.providerName);
          applyProviderRouteModel(message);
          // 气泡可能已经在流式（路由事件晚于 message_start）：就地补上/更新归属行。
          if (state.currentMsgEl) attachLiveRouteAttribution(state.currentMsgEl);
          host.updateProviderBtn?.();
          break;
        case 'provider_auto_route': {
          // Policy selection is only a reservation. The attempt-owned route
          // event above is the authority that a physical provider actually began;
          // this only narrates the difficulty verdict behind the reservation.
          if ((message.routePhase !== 'selected' && message.routePhase !== 'switched')
              || !message.routing || typeof message.routing !== 'object') break;
          const pendingNote = autoRouteNoteEl && autoRouteNoteEl.isConnected ? autoRouteNoteEl : null;
          autoRouteNoteEl = null;
          // Turns nobody asked Jev about (continuations, nudges) stay silent.
          if (!pendingNote && message.routing.code === 'jev_not_prepared') break;
          const note = formatAutoRouteNote(message, host.translate);
          if (!note) { pendingNote?.remove?.(); break; }
          const noteEl = pendingNote || host.addSystemMsg?.(note);
          if (pendingNote) pendingNote.textContent = note;
          // Same key as the persisted history record, so a replay adopts this line.
          if (noteEl?.dataset && message.noteClientMsgId) noteEl.dataset.clientMsgId = message.noteClientMsgId;
          if (noteEl) {
            global.MultiCCChatAutoRouteDetail?.decorateNote?.(noteEl, message, { translate: host.translate });
          }
          break;
        }
        case 'system':
          if (message.subtype === 'init') applySystemInit(message);
          else if (message.subtype === 'cli_handoff_applied' && message.fromCli && message.toCli) {
            // The server cannot know this page's language, so it sends the lane
            // pair and the reason and lets us write the sentence. `message.message`
            // stays the fallback: history persisted before these fields existed
            // only carries that string.
            host.addSystemMsg?.(tr(
              ['history_clear_keep', 'manual_native_context_rotate', 'auto_native_context_rotate'].includes(message.reason)
                ? 'cliHandoffAppliedCheckpoint'
                : 'cliHandoffAppliedTransfer',
              { from: canonicalCli(message.fromCli), to: canonicalCli(message.toCli) },
            ));
          } else if (message.subtype === 'agent_notes' && Array.isArray(message.notes)) host.addAgentNotes?.(message.notes);
          else if (message.message) {
            const handled = !!(message.authAction && typeof host.addAuthActionMsg === 'function'
              && host.addAuthActionMsg(message.message, message.authAction) === true);
            if (!handled) host.addSystemMsg?.(message.message);
          }
          break;
        case 'session_id':
          if (message.id) {
            state.sessionId = message.id;
            host.refreshNotifyPreference?.();
            if (!host.getSessionName?.()) host.updateTabIdentity?.(message.id);
          }
          break;
        case 'session_configuration_pending':
        case 'session_configuration_applied':
          // The bar still on screen describes the OLD lane's 429; keeping it
          // after the user switched makes the new lane look broken too.
          liveUi.clearApiError?.();
          if (message.agyDefaultChanged) {
            global.MultiCCChatRateLimit?.onAgyGlobalAccountChanged?.();
          }
          host.loadSessionModel?.();
          break;
        case 'cli_switched':
          host.applyCliSwitchState?.(message);
          liveUi.clearApiError?.();
          // Same keys the App renders (chat_provider.dart) — one wording, two
          // clients. The lane labels themselves are catalog data, not text.
          host.addSystemMsg?.('⇄ ' + tr('cliSwitched', {
            from: cliLabel(message.fromCli),
            to: cliLabel(message.cli),
            resumed: message.reusedTarget ? tr('cliSessionResumedSuffix') : '',
          }));
          // 继承的子 agent 路由随切换被改（清除 / 换成目标家族默认 / 从无到有）：
          // 沉默地改变计费线路曾是用户陷阱，这里明说。family 的显示名与 CLI 标签同源。
          if (message.subagentChange && typeof message.subagentChange === 'object') {
            const change = message.subagentChange;
            const familyLabel = change.family === 'codex'
              ? (host.cliMeta?.codex?.label || 'Codex')
              : (host.cliMeta?.claude?.label || 'Claude Code');
            if (change.from && !change.to) {
              host.addSystemMsg?.('⇄ ' + tr('cliSubagentRouteDropped', { family: familyLabel }));
            } else if (change.to) {
              host.addSystemMsg?.('⇄ ' + tr(change.from ? 'cliSubagentRouteReplaced' : 'cliSubagentRouteApplied',
                { family: familyLabel, line: change.to.name || change.to.providerId || '', model: change.to.model || '' }));
            }
          }
          host.loadSessionModel?.();
          break;
        case 'stream_event':
          clearWriterFenceError();
          handleStreamEvent(message.event, expectedGeneration, message.turnId);
          break;
        case 'assistant':
          applyAssistantProviderModel(message);
          finalizeAssistantMsg(message.message, message.turnId);
          break;
        case 'reasoning': handleReasoningFrame(message); break;
        case 'turn_progress': handleTurnProgress(message); break;
        case 'part_delta': handlePartDelta(message); break;
        case 'provider_transport_metrics': host.tokenRate?.noteTransportMetrics(message); break;
        case 'user':
          if (message.tool_use_result || message.message?.content) handleToolResult(message);
          break;
        case 'held_query_boundary': handleHeldQueryBoundary(message); break;
        case 'result':
          clearWriterFenceError();
          handleResult(message);
          break;
        case 'provider_token_stats':
          if (message.windows) { state.providerTokenWindows = message.windows; host.updateContextBar?.(); }
          break;
        case 'role_token_stats':
          if (message.role) {
            state.roleTokens = {
              main: message.role.main || null,
              sub: message.role.sub || null,
              subByProvider: message.role.subByProvider || [],
              mainByProvider: message.role.mainByProvider || [],
            };
            if (state.currentMsgEl && state.isStreaming) {
              liveUi.attachUsageLine(state.currentMsgEl, null, state.roleTokens);
            }
            host.updateContextBar?.();
          }
          break;
        case 'monitor_started':
          if (message.background !== false) liveUi.pushDanmaku('start', message.description || message.command || tr('backgroundTaskUnnamed'), message.task_id, message);
          break;
        case 'monitor_done':
          if (message.background !== false) {
            // Interrupted (restart killed the process, reap, or the
            // post-restart journal replay) is not success and not failure —
            // render it as the neutral historical state, never a spinner.
            liveUi.pushDanmaku(
              message.status === 'error' || message.status === 'failed' ? 'fail'
                : message.status === 'interrupted' ? 'stale' : 'done',
              message.summary || message.description || tr('backgroundTaskUnnamed'), message.task_id, message,
            );
          }
          break;
        case 'monitor_progress':
          if (message.background !== false) {
            liveUi.pushDanmaku('progress', message.description || tr('backgroundTaskStillRunning'), message.task_id, message);
          }
          break;
        case 'progress_heartbeat':
          activeProgressTurnId = String(message.turnId || 'active');
          host.noteTurnHeartbeat?.(message);
          liveUi.pushDanmaku('progress', formatProgressHeartbeat(message, host.translate), `turn:${activeProgressTurnId}`);
          break;
        case 'background_tasks':
          liveUi.reconcileDanmakuTasks?.(message.tasks || []);
          break;
        case 'chat_msg_meta':
          handleCommittedMessage(message);
          break;
        case 'chat_msg_deleted':
          if (message.id) host.removeHistoryMessageById?.(message.id);
          break;
        case 'chat_history':
          host.applyHistoryPlan?.(historyStore.acceptHistory(message, historyView.visibleIds()));
          if (queueSnapshot) reconcileSessionQueue(queueSnapshot);
          break;
        case 'chat_history_reset': handleHistoryReset(message); break;
        // A turn's task attribution is decided when the turn ends, which is
        // after its bubbles are already on screen. Patch those bubbles rather
        // than reload the page: the quote action reads the attribution off the
        // DOM, and a re-render would drop the live tail mid-answer.
        case 'chat_history_annotation':
          historyView.annotateAttribution?.(message.messages);
          break;
        case 'native_context_rotated':
          host.addSystemMsg?.(message.reused
            ? host.translate?.('rotateNativeContextReused')
            : host.translate?.('rotateNativeContextDone'));
          host.showNotifyToast?.(
            message.reused
              ? host.translate?.('rotateNativeContextReused')
              : host.translate?.('rotateNativeContextDone'),
            'completed',
          );
          break;
        case 'native_context_rotation_rejected':
          host.showNotifyToast?.(
            message.code === 'background_tasks_running'
              ? host.translate?.('rotateNativeContextBackgroundBusy')
              : host.translate?.('rotateNativeContextBusy'),
            'waiting',
          );
          break;
        case 'task_state': {
          liveUi.renderAuxClassify(message.goal, message.phase, message.classifyState, message.taskShortCode, {
            auxUnhealthy: message.auxUnhealthy, auxUnhealthySince: message.auxUnhealthySince,
            goalState: message.goalState || null,
            cancelledAt: message.cancelledAt || null,
            cancelReason: message.cancelReason || null,
          });
          // The frame carries the persisted upstream-error envelope on the same
          // contract as api_error_policy (multicc_core::chat_task_state_frame). That
          // live event is never replayed, so this field is the only way a
          // reopened page can re-render the bar. Only a user-stopped turn
          // (user_cancelled / legacy no-reason cancelledAt) suppresses it;
          // server_restart / provider_cancelled interruptions remain faults.
          if (Object.prototype.hasOwnProperty.call(message, 'apiError')) {
            const apiError = message.apiError;
            const cancelReason = String(message.cancelReason || '').trim();
            const isUserCancelled = Boolean(message.cancelledAt)
              && (!cancelReason || cancelReason === 'user_cancelled');
            if (apiError && !isUserCancelled) {
              liveUi.renderApiError?.(apiError);
              // offer() is idempotent (chat-doctor.js), so every broadcast may
              // re-ask; only terminal failures get the doctor, as on the live
              // api_error_policy path below.
              if (apiError.action !== 'retry') host.offerDoctor?.(global.document?.getElementById('api-error-bar'));
            } else {
              liveUi.clearApiError?.();
            }
          }
          break;
        }
        // Aux health flipped while this page was open. The judgement on the bar
        // is the one Aux stopped revising, so the bar has to be repainted — no
        // further task_state is coming for this session.
        case 'aux_verdict_staleness':
          liveUi.applyAuxVerdictStaleness?.(message);
          break;
        case 'user_input_required':
          state.pendingUserInputRequestId = message.requestId || null;
          if (host.renderPendingUserInput?.(message) !== true) {
            host.addSystemMsg?.([
              tr('pendingInputNeedsConfirm') + (message.question || tr('pendingInputFallback')),
              Array.isArray(message.options) && message.options.length
                ? message.options.map((option, index) => `${index + 1}. ${option}`).join('\n')
                : '',
            ].filter(Boolean).join('\n'));
          }
          break;
        case 'user_input_resolved':
          // Another window (or this one) consumed the wait_user prompt. Tear the
          // card down everywhere — consumeUserInputRequestId is idempotent, so the
          // answering window's own copy is a harmless no-op.
          host.consumeUserInputRequestId?.(message.requestId);
          break;
        case 'message_admission_progress': {
          const clientMsgId = typeof message.clientMsgId === 'string' ? message.clientMsgId.trim() : '';
          const text = typeof message.message === 'string' ? message.message : '';
          if (queuedClientIds.has(clientMsgId) && message.state !== 'failed') break;
          if (clientMsgId) pendingAdmissionIds.add(clientMsgId);
          if (clientMsgId && text && !queuedClientIds.has(clientMsgId) && !historyView.findByClientMsgId?.(clientMsgId)) {
            host.addUserMessage?.(text, clientMsgId);
          }
          if (message.stage === 'auto_provider_routing' && message.state === 'waiting') {
            // Behind a live turn the message only queues; its verdict line lands
            // when its own turn starts instead of inside the running answer.
            if (!state.isStreaming && !(autoRouteNoteEl && autoRouteNoteEl.isConnected)) {
              autoRouteNoteEl = host.addSystemMsg?.(host.translate?.('autoRouteJudging')) || null;
            }
            if (!state.isStreaming) liveUi.showThinking(host.translate?.('autoRouteJudging'));
            break;
          }
          if (message.state === 'failed') {
            autoRouteNoteEl?.remove?.();
            autoRouteNoteEl = null;
            if (clientMsgId) pendingAdmissionIds.delete(clientMsgId);
            if (!state.isStreaming) {
              if (pendingAdmissionIds.size) liveUi.showThinking(tr(ADMISSION_PROGRESS_LABELS.waiting));
              else liveUi.hideThinking();
            }
            const detail = admissionDetail(message.rootCause) || admissionDetail(message.code);
            host.addSystemMsg?.(detail
              ? tr('admissionDeliveryFailedWithCause', { cause: detail })
              : tr('admissionDeliveryFailed'));
            host.showNotifyToast?.(tr('admissionDeliveryFailedToast'), 'error');
            break;
          }
          const baseLabel = message.state === 'skipped'
            ? ADMISSION_PROGRESS_LABELS[message.reason] || ADMISSION_PROGRESS_LABELS.memory_distill_skipped
            : ADMISSION_PROGRESS_LABELS[message.state] || ADMISSION_PROGRESS_LABELS.waiting;
          const rootCause = message.reason === 'memory_distill_failed'
            ? admissionDetail(message.rootCause)
            : '';
          const label = rootCause
            ? tr('admissionMemoryFailedWithCause', { cause: rootCause })
            : tr(baseLabel);
          if (message.state === 'skipped' && message.reason === 'memory_distill_failed') {
            host.showNotifyToast?.(label, 'running');
            host.addSystemMsg?.(label);
          }
          if (!state.isStreaming) liveUi.showThinking(label);
          break;
        }
        case 'session_queue': {
          // A claimed message has left `items` and its transcript record only
          // appears when the turn starts. Until then the snapshot's `active`
          // carries the sender's text, so any reload/reconnect can re-render
          // the user bubble the optimistic send copy lost.
          const activeInput = message.active && !message.active.startedAt
            && typeof message.active.clientMsgId === 'string'
            && message.active.clientMsgId.trim()
            && typeof message.active.text === 'string'
            && message.active.text
            ? message.active : null;
          if (activeInput && !historyView.findByClientMsgId?.(activeInput.clientMsgId)) {
            host.addUserMessage?.(activeInput.text, activeInput.clientMsgId);
          }
          // Immediate input keeps its optimistic bubble; queued input moves to
          // the FIFO until the scheduler claims/starts it. Promote the user
          // bubble symmetrically on immediate `queued: false` and on FIFO
          // `claimed` / `started` continuations before reconciling the dock.
          if (message.event === 'queued' || message.event === 'started' || message.event === 'claimed') {
            const text = typeof message.message === 'string' ? message.message : '';
            const clientMsgId = typeof message.clientMsgId === 'string' ? message.clientMsgId.trim() : '';
            const promoted = (message.event === 'queued' && message.queued === false)
              || message.event === 'started'
              || message.event === 'claimed';
            if (promoted && text && clientMsgId) {
              if (!historyView.findByClientMsgId?.(clientMsgId)) host.addUserMessage?.(text, clientMsgId);
            }
            if (clientMsgId && pendingAdmissionIds.delete(clientMsgId) && !state.isStreaming) {
              if (promoted) liveUi.showThinking(tr(ADMISSION_PROGRESS_LABELS.starting));
              else if (pendingAdmissionIds.size === 0) liveUi.hideThinking();
            }
          }
          reconcileSessionQueue(message);
          if (message.event === 'queued' && message.queued !== false) {
            host.showNotifyToast?.(
              message.queuePosition
                ? tr('queuedMessagePosition', { n: message.queuePosition })
                : tr('queuedMessagePersisted'),
              'running',
            );
          } else if (message.event === 'frozen') {
            host.addSystemMsg?.(tr('sessionQueueFrozen', {
              reason: message.freezeReason || tr('sessionQueueFrozenDefault'),
            }));
          } else if (message.event === 'started') {
            host.showNotifyToast?.(tr('sessionQueueHeadStarted'), 'running');
          }
          break;
        }
        case 'api_error_policy': {
          // Structured upstream error state from the centralized policy — the
          // same event the App renders via ApiErrorPolicyState. The bar is
          // turn-scoped: the next stream_start clears it, and a failed retry
          // re-shows it with the fresh decision.
          liveUi.renderApiError?.(message);
          if (message.state !== 'retry_wait' && message.action !== 'retry') host.offerDoctor?.(global.document?.getElementById('api-error-bar'));
          break;
        }
        case 'provider_limit_updated': {
          global.MultiCCChatRateLimit?.consumeProviderLimitSnapshot?.(message);
          break;
        }
        case 'rate_limit_event': {
          const limit = global.MultiCCChatRateLimit?.consumeRateLimitEvent(
            message.rate_limit_info,
            host.getSessionName?.(),
            message.bar,
          );
          if (limit) {
            state.claudeFiveHourRateLimit = limit;
          }
          break;
        }
        case 'usage_balance_event': {
          global.MultiCCChatRateLimit?.consumeBalanceEvent(
            message.balance_info,
            host.getSessionName?.(),
            message.bar,
          );
          break;
        }
        case 'stream_start': {
          clearWriterFenceError();
          // Server-broadcast turn begin (all CLIs; adapter CLIs like opencode
          // have no native message_start, so without this their isStreaming
          // stayed false all turn and isStreaming-gated guards misfired).
          // A new turn supersedes any stale upstream-error bar; if the turn
          // fails again a fresh api_error_policy event re-shows it.
          const started = runTurnTransition(lc => lc.beginTurn({
            source: 'stream_start',
            turnId: message.turnId,
          }));
          if (started?.effects.wasCancelling) break;
          liveUi.clearApiError?.();
          pendingAdmissionIds.clear();
          state.roleTokens = { main: null, sub: null, subByProvider: [], mainByProvider: [] };
          state.liveStreamUsage = null;
          state.lastFinishedText = '';
          state.lastFinishedToolIds = null;
          applyLifecycleUi(started);
          break;
        }
        case 'stream_end': {
          clearWriterFenceError();
          const ended = runTurnTransition(lc => lc.completeTurn({
            source: 'stream_end',
            turnId: message.turnId,
          }));
          if (ended?.effects.bubble === 'finish') {
            finishStreaming();
          }
          applyLifecycleUi(ended);
          liveUi.settleTurnScopedDanmaku?.();
          finishTurnProgress('done', 'turnProgressDone');
          // Refresh OpenCode Go quota after every turn end (debounced 60s
          // inside refreshOpenCodeQuota on error, no-op under non-opencode CLIs).
          // Skip when streaming was cancelled to avoid spurious fetches right
          // after the user aborts a turn.
          if (!ended?.effects.wasPendingCancel && !ended?.effects.wasCancelling) {
            global.MultiCCChatRateLimit?.refreshAgyQuota?.();
            global.MultiCCChatRateLimit?.refreshOpenCodeQuota?.();
            global.MultiCCChatRateLimit?.refreshQoderQuota?.();
            global.MultiCCChatRateLimit?.refreshCodexQuota?.();
            global.MultiCCChatRateLimit?.refreshArkQuota?.();
            global.MultiCCChatRateLimit?.refreshKimiQuota?.();
          }
          break;
        }
        case 'notify': {
          // A frame carries the classify LETTER when the server had one; the
          // coarse state (succeeded/waiting/error) otherwise. Both resolve
          // through the shared copy table (liveUi.classifyDisplay), so a
          // letter-less frame speaks exactly what the bar shows — no second,
          // hand-written fallback that drifts from it. C is retired (the parser
          // collapses it to W) and P is mid-turn: neither has anything to
          // announce, and the table is what says so (`voice === null`).
          const classifyState = message.classifyState || null;
          const display = liveUi.classifyDisplay(classifyState || message.state);
          if (message.state === 'running' || !display.voice) {
            host.showNotifyToast?.(message.message || tr('taskInProgress'), 'running');
            break;
          }
          const completionVoice = classifyState === 'D'
            ? taskAwareCompletionVoice(message, display.voice) : '';
          host.speakNotify?.(completionVoice || display.voice, display.ding);
          break;
        }
        case 'unattended_state':
          // 无人值守监督器的状态帧：服务端每次变更都广播，连接时也会重放一次。
          // null 表示这个会话从未启用过（或被清空），面板据此回到「未启用」。
          // v2 起每次判定还会追加一条 UI-only 轨迹；后端可以塞在状态帧里，
          // 也可以单独发 unattended_trace —— 两条路都收。
          if (message.trace) host.applyUnattendedTrace?.(message.trace);
          host.applyUnattendedState?.(message.unattended == null ? null : message.unattended);
          break;
        case 'unattended_trace':
          // 判定轨迹的实时广播（Backend notes v2）：entry 带持久 id，渲染一次、
          // 重连后的历史回放按同一 id 复用节点。缺 entry 时退到 message 文本。
          host.applyUnattendedTrace?.(message.entry || message.trace || message.message || message);
          break;
        case 'error':
          if (isRecoverableCodexReconnectErrorText(message.error || '')) {
            host.warn?.('[multicc/chat] suppressed recoverable codex reconnect');
            break;
          }
          // A refusal that carries its own reason is shown as prose: the bare
          // code tells the person waiting to send nothing they can act on.
          {
            const BARE_ERROR_KEYS = {
              task_switching: 'taskSwitchingRefused',
              air_request_failed: 'chatErrAirRequestFailed',
              workspace_directory_missing: 'chatErrWorkspaceDirectoryMissing',
              workspace_directory_path_missing: 'chatErrWorkspaceDirectoryMissing',
              workspace_directory_not_found: 'chatErrWorkspaceDirectoryMissing',
              workspace_git_repo_missing: 'chatErrWorkspaceGitRepoMissing',
              workspace_base_branch_missing: 'chatErrWorkspaceBaseBranchMissing',
              workspace_branch_missing: 'chatErrWorkspaceBranchMissing',
              workspace_worktree_missing: 'chatErrWorkspaceWorktreeMissing',
              session_workspace_unavailable: 'chatErrSessionWorkspaceUnavailable',
            };
            const isWriterFence = message.code === 'writer_stop_unverified';
            if (isWriterFence) clearWriterFenceError();
            const bareKey = BARE_ERROR_KEYS[message.error];
            const translatedBare = bareKey && typeof host.translate === 'function'
              ? host.translate(bareKey)
              : '';
            const rawError = translatedBare && translatedBare !== bareKey
              ? translatedBare
              : (message.error || 'Unknown chat error');
            const localizedFence = isWriterFence && typeof host.translate === 'function'
              ? host.translate('writerStopUnverifiedNotice', { detail: rawError })
              : '';
            const lineText = isWriterFence && localizedFence && localizedFence !== 'writerStopUnverifiedNotice'
              ? localizedFence
              : `Error: ${rawError}`;
            const errorLine = host.addSystemMsg?.(lineText);
            // Same key as the persisted history record (src/chat/error-persistence.js),
            // so a replay adopts this line instead of drawing the error twice.
            if (errorLine?.dataset && message.errorClientMsgId) errorLine.dataset.clientMsgId = message.errorClientMsgId;
            if (isWriterFence) {
              if (errorLine?.dataset) errorLine.dataset.writerFence = '1';
              writerFenceErrorEl = errorLine || null;
            }
            host.offerDoctor?.(errorLine);
          }
          const failed = runTurnTransition(lc => lc.completeTurn({
            source: 'error',
            turnId: message.turnId,
          }));
          finishStreaming();
          applyLifecycleUi(failed);
          liveUi.settleTurnScopedDanmaku?.();
          finishTurnProgress('fail', 'turnProgressFailed');
          break;
        default: break;
      }
      return true;
    }

    // 自动选线时用户看不见「这一轮到底落在哪条线路上」：路由事件一到，就把归属行
    // （「由 车道 · 线路 · 模型 产出」，与轮末 result 落地的是同一行）提前挂到还在
    // 流式的气泡上。result 到来时 attachModelAttribution 先清后挂，服务端算出的最终
    // 归属原位替换这份提前量；中途 failover 换线路同样只更新这一行，绝不挂出第二行。
    function liveRouteAttribution() {
      if (state.sessionProviderSelection?.mode !== 'auto') return null;
      const providerId = state.activeProviderId || '';
      const providerName = state.activeProviderName || '';
      const model = state.activeProviderModel || '';
      if (!providerId && !providerName && !model) return null;
      return { cli: state.currentCli || '', providerId, providerName, model };
    }
    function attachLiveRouteAttribution(bubble) {
      const attribution = liveRouteAttribution();
      if (!attribution || !bubble) return;
      liveUi.attachModelAttribution?.(bubble, attribution);
    }

    // 刷新 / 断线重连时，「正在生成」的那条回复是按历史消息重画出来的
    // （renderAssistant 只画定稿形态），这里把它恢复成和直播气泡一样：底部动态点
    // + 当前仍在跑的工具状态 + 步骤进度清单 + 自动选线时同一行最右端的归属。
    // chat.js 的 applyHistoryPlan 接管流式尾巴时调用。
    function adoptStreamingBubble(bubble) {
      const content = bubble?.querySelector?.('.msg-content');
      if (!content) return;
      content.classList.add('streaming-dot');
      historyView.refreshToolSummary?.(content);
      liveUi.ensureStreamTail?.(bubble);
      attachLiveRouteAttribution(bubble);
      const existingProgress = content.querySelector?.('.turn-progress-live')?._multiccProgress;
      if (existingProgress) {
        state.hasTurnProgress = true;
        const tailText = formatTurnProgressTail(existingProgress);
        if (tailText) liveUi.setStreamStatus?.(bubble, 'tool', tailText, tailText);
      }
      const tools = state.currentToolCards ? Array.from(state.currentToolCards.values()) : [];
      let activeTool = null;
      const extractSteps = global.MultiCCChatHistoryView?.extractLatestStepsFromTools;
      let latestSteps = typeof extractSteps === 'function' ? extractSteps(tools) : null;
      for (const tool of tools) {
        if (!tool) continue;
        if (!extractSteps && tool.inputJson) {
          const rawName = String(tool.name || '').toLowerCase();
          if (rawName === 'update_steps' || rawName === 'todowrite' || rawName === 'update_plan' || rawName === 'todo_list') {
            try {
              const parsed = JSON.parse(tool.inputJson);
              const steps = normalizeStepsForLive(parsed);
              if (steps) latestSteps = steps;
            } catch (_) {}
          }
        }
        if (tool.name === 'Thinking') continue;
        const stillRunning = !Number.isFinite(tool.endedAt)
          && (!tool.card?.classList || tool.card.classList.contains('tool-running'));
        if (stillRunning) activeTool = tool;
      }
      if (latestSteps) historyView.renderStepsProgress?.(content, latestSteps);
      if (activeTool) noteToolActivity(activeTool, bubble);
    }

    function createAssistantBubble() {
      const bubble = historyView.createAssistantBubble(true);
      liveUi.ensureStreamTail?.(bubble);
      attachLiveRouteAttribution(bubble);
      host.maybeScrollToBottom?.();
      return bubble;
    }

    function handleStreamEvent(event, expectedGeneration, frameTurnId) {
      if (!event || !isOwned(expectedGeneration)) return false;
      switch (event.type) {
        case 'message_start': {
          const started = runTurnTransition(lc => lc.onLiveOutput({
            source: 'message_start',
            turnId: frameTurnId,
          }));
          if (started?.effects.wasCancelling) break;
          state.hasTurnProgress = false;
          state.lastFinishedText = '';
          state.lastFinishedToolIds = null;
          if (!state.currentMsgEl) state.currentMsgEl = createAssistantBubble();
          else if (state.currentTextContent && !state.currentTextContent.endsWith('\n\n')) state.currentTextContent += '\n\n';
          applyLifecycleUi(started);
          host.tokenRate?.noteRequest();
          if (event.message?.usage) {
            // One request's own prompt accounting — the exact context size.
            host.noteRequestUsage?.(event.message.usage);
            state.liveStreamUsage = liveUi.accumulateLiveUsage(event.message.usage, state.liveStreamUsage, 'start');
            liveUi.attachUsageLine(state.currentMsgEl, null, state.roleTokens.main
              ? state.roleTokens : { main: state.liveStreamUsage, sub: null, subByProvider: [] });
          }
          break;
        }
        case 'content_block_start': {
          state.activeContentIndex = event.index;
          host.tokenRate?.noteBlock(/thinking/.test(event.content_block?.type || '') ? 'thinking' : 'output');
          if (event.content_block?.type === 'text') state.activeContentType = 'text';
          else if (event.content_block?.type === 'tool_use') {
            state.activeContentType = 'tool_use';
            const live = runTurnTransition(lc => lc.onLiveOutput({
              source: 'live_stream',
              turnId: frameTurnId,
            }));
            if (live?.effects.wasCancelling) break;
            applyLifecycleUi(live);
            // Out-of-order/replayed frames can deliver tool_use before
            // message_start created the bubble - without this the querySelector
            // below is a TypeError that kills the whole event switch.
            if (!state.currentMsgEl) state.currentMsgEl = createAssistantBubble();
            const card = historyView.createToolCard(event.content_block.name, event.content_block.id);
            state.currentToolCards.set(event.index, {
              card, inputJson: '', name: event.content_block.name, id: event.content_block.id,
              startedAt: Date.now(),
            });
            historyView.appendToolCard(state.currentMsgEl.querySelector('.msg-content'), card);
            noteToolActivity(state.currentToolCards.get(event.index));
          }
          break;
        }
        case 'content_block_delta':
          if (event.delta?.type === 'text_delta' && event.delta.text) {
            const live = runTurnTransition(lc => lc.onLiveOutput({
              source: 'live_stream',
              turnId: frameTurnId,
            }));
            if (live?.effects.wasCancelling) break;
            if (!state.currentMsgEl) state.currentMsgEl = createAssistantBubble();
            liveUi.hideThinking?.();
            applyLifecycleUi(live);
            settleThinkingCards();
            state.currentTextContent += event.delta.text;
            host.renderCurrentText?.();
            host.maybeScrollToBottom?.();
          } else if (event.delta?.type === 'thinking_delta' && event.delta.thinking) {
            // Not rendered live, but it is output the model is generating —
            // without it a long think reads as a stalled stream on the speed chip.
            host.tokenRate?.noteChunk(event.delta.thinking);
          } else if (event.delta?.type === 'input_json_delta' && event.delta.partial_json) {
            host.tokenRate?.noteChunk(event.delta.partial_json);
            const tool = state.currentToolCards.get(event.index);
            if (tool) { tool.inputJson += event.delta.partial_json; updateToolInput(tool); }
          }
          break;
        case 'content_block_stop':
          host.tokenRate?.noteBlock(null);
          state.activeContentType = null;
          state.activeContentIndex = -1;
          break;
        case 'message_delta':
          if (event.usage) {
            host.tokenRate?.noteUsage(event.usage.output_tokens);
            host.updateContextBar?.(event.usage);
            state.liveStreamUsage = liveUi.accumulateLiveUsage(event.usage, state.liveStreamUsage, 'delta');
            if (state.currentMsgEl) {
              liveUi.attachUsageLine(state.currentMsgEl, null, state.roleTokens.main
                ? state.roleTokens : { main: state.liveStreamUsage, sub: null, subByProvider: [] });
            }
          }
          break;
        case 'message_stop': host.tokenRate?.noteOutputBoundary?.(); break;
        default: break;
      }
      return true;
    }

    function handleToolResult(message) {
      const content = message.message?.content;
      if (!content) return;
      // A tool result means the model finished reasoning and acted: close the
      // open Thinking span before the cards are read for the trajectory.
      settleThinkingCards();
      for (const result of (Array.isArray(content) ? content : [content])) {
        if (result.type !== 'tool_result') continue;
        host.tokenRate?.noteOutputBoundary?.();
        for (const tool of state.currentToolCards.values()) {
          if (tool.id !== result.tool_use_id) continue;
          const text = typeof result.content === 'string' ? result.content
            : Array.isArray(result.content)
              ? result.content.map(item => item.text || '').join('')
              : JSON.stringify(result.content);
          tool.endedAt = Date.now();
          tool.isError = !!result.is_error;
          historyView.addToolResult(tool, text, result.is_error);
          break;
        }
      }
      host.maybeScrollToBottom?.();
    }

    function normalizeStepsForLive(parsed) {
      const helper = global.MultiCCChatHistoryView?.normalizeStepItems;
      if (typeof helper === 'function') return helper(parsed);
      if (!parsed || typeof parsed !== 'object') return null;
      const raw = Array.isArray(parsed.steps) ? parsed.steps : (Array.isArray(parsed.todos) ? parsed.todos : null);
      if (!raw || !raw.length) return null;
      const items = [];
      for (const item of raw) {
        if (!item || typeof item !== 'object') continue;
        const rawStatus = String(item.status || '').trim().toLowerCase();
        const status = (rawStatus === 'done' || rawStatus === 'completed') ? 'done'
          : (rawStatus === 'in_progress' || rawStatus === 'running') ? 'in_progress'
          : (rawStatus === 'failed' || rawStatus === 'error') ? 'failed'
          : (rawStatus === 'skipped' || rawStatus === 'cancelled') ? 'skipped'
          : 'pending';
        const title = String(
          (status === 'in_progress' && item.activeForm)
            ? item.activeForm
            : (item.title || item.content || item.activeForm || '')
        ).replace(/\s+/g, ' ').trim();
        if (title) items.push({ title, status });
      }
      return items.length ? items : null;
    }

    function extractToolSummaryForActivity(name, parsed) {
      const helper = global.MultiCCChatHistoryView?.extractToolSummary;
      if (typeof helper === 'function') return helper(name, parsed);
      const p = parsed && typeof parsed === 'object' ? parsed : {};
      const key = String(name || '').trim().toLowerCase();
      if (key === 'update_steps' || key === 'todowrite' || key === 'update_plan' || key === 'todo_list') {
        const steps = normalizeStepsForLive(p);
        if (steps) {
          const done = steps.filter(step => step.status === 'done').length;
          const active = steps.find(step => step.status === 'in_progress');
          if (active) return `${done}/${steps.length} · ${active.title}`;
          if (done === steps.length) return `${done}/${steps.length} 已完成`;
          return `${done}/${steps.length}`;
        }
      }
      const pick = p.description || p.toolSummary || p.command || p.CommandLine || p.cmd
        || p.pattern || p.Query || p.query
        || p.file_path || p.path || p.Path || p.TargetFile || p.AbsolutePath
        || p.DirectoryPath || p.SearchPath
        || p.url || p.prompt || p.Prompt || p.Role || p.subject || '';
      return String(pick == null ? '' : pick).replace(/\s+/g, ' ').trim();
    }

    function formatTurnProgressTail(progress) {
      const helper = global.MultiCCChatTurnProgress?.formatTailFromProgress;
      if (typeof helper === 'function') return helper(progress);
      if (!progress || typeof progress !== 'object') return '';
      const parts = [progress.stageLabel, progress.activeSummary].filter(Boolean);
      const joined = parts.join(' · ');
      return joined.length > 120 ? joined.slice(0, 119) + '…' : joined;
    }

    function handleTurnProgress(message) {
      if (!message || typeof message !== 'object') return;
      const live = runTurnTransition(lc => lc.onLiveOutput({
        source: 'live_stream',
        turnId: message.turnId,
      }));
      if (live?.effects.wasCancelling) return;
      if (!state.currentMsgEl) state.currentMsgEl = createAssistantBubble();
      liveUi.hideThinking?.();
      applyLifecycleUi(live);
      const contentEl = state.currentMsgEl.querySelector?.('.msg-content');
      if (!contentEl) return;
      state.hasTurnProgress = true;
      historyView.renderTurnProgress?.(contentEl, message);
      historyView.refreshToolSummary?.(contentEl);
      const tailText = formatTurnProgressTail(message);
      if (tailText) {
        liveUi.setStreamStatus?.(state.currentMsgEl, 'tool', tailText, tailText);
      }
      host.maybeScrollToBottom?.();
    }

    function handleReasoningFrame(message) {
      const text = typeof message?.text === 'string' ? message.text : '';
      if (!text) return;
      const live = runTurnTransition(lc => lc.onLiveOutput({
        source: 'live_stream',
        turnId: message.turnId,
      }));
      if (live?.effects.wasCancelling) return;
      if (!state.currentMsgEl) state.currentMsgEl = createAssistantBubble();
      liveUi.hideThinking?.();
      applyLifecycleUi(live);
      const rid = String(message.id || 'cli-reasoning');
      let tool = state.currentToolCards.get(`id:${rid}`);
      if (!tool) {
        const card = historyView.createToolCard('Thinking', rid);
        tool = { card, inputJson: '{}', name: 'Thinking', id: rid, reasoning: '', startedAt: Date.now() };
        state.currentToolCards.set(`id:${rid}`, tool);
        historyView.appendToolCard(state.currentMsgEl.querySelector('.msg-content'), card);
      }
      const prevLen = (tool.reasoning || '').length;
      if (message.snapshot === true) {
        const delta = text.length > prevLen && text.startsWith(tool.reasoning || '')
          ? text.slice(prevLen)
          : text;
        if (delta) host.tokenRate?.noteChunk(delta);
        tool.reasoning = text;
      } else {
        host.tokenRate?.noteChunk(text);
        tool.reasoning = (tool.reasoning || '') + text;
      }
      tool.inputJson = JSON.stringify({ text: tool.reasoning });
      updateToolInput(tool);
      host.maybeScrollToBottom?.();
    }

    // 主流程最近一次工具调用 → 底部状态行（没有后台任务时显示）。摘要字段与工具卡片
    // 标题（chat-history-view updateToolInput）取同一组，所以两处念的是同一句话。
    // Thinking 是推理过程不是动作，不覆盖上一条工具。
    function noteToolActivity(tool, targetBubble) {
      if (state.hasTurnProgress) return;
      const bubble = targetBubble || state.currentMsgEl;
      if (!tool || tool.name === 'Thinking' || !bubble) return;
      let parsed = {};
      const trimmedInput = String(tool.inputJson || '').trim();
      if (trimmedInput.endsWith('}') || trimmedInput.endsWith(']')) {
        try { parsed = JSON.parse(trimmedInput) || {}; } catch (_) { parsed = {}; }
      }
      const name = String(tool.name || 'Tool');
      const summary = extractToolSummaryForActivity(name, parsed);
      const text = summary ? `${name} · ${summary.length > 120 ? summary.slice(0, 119) + '…' : summary}` : name;
      liveUi.setStreamStatus?.(bubble, 'tool', text, summary ? `${name} · ${summary}` : name);
    }

    function updateToolInput(tool) {
      historyView.updateToolInput(tool);
      const running = !tool?.card?.classList || tool.card.classList.contains('tool-running');
      if (running && !Number.isFinite(tool?.endedAt)) noteToolActivity(tool);
    }

    function findCurrentToolCardById(id) {
      for (const tool of state.currentToolCards.values()) if (tool.id === id) return tool;
      return null;
    }

    function finalizeAssistantMsg(message, frameTurnId) {
      if (!message?.content) return;
      const live = runTurnTransition(lc => lc.onLiveOutput({
        source: 'assistant_snapshot',
        turnId: frameTurnId,
      }));
      if (live?.effects.wasCancelling) return;
      liveUi.hideThinking();
      applyLifecycleUi(live);
      const blocks = Array.isArray(message.content) ? message.content : [];
      const lateFinishedTextSnapshot = !state.currentMsgEl && !state.isStreaming
        && message.textSnapshot === true && !!state.lastFinishedText
        && blocks.some(b => b && b.type === 'text' && b.text === state.lastFinishedText);
      for (const block of blocks) {
        if (block.type === 'text' && block.text) {
          if (!state.currentMsgEl) {
            // Late/replayed full snapshot arriving after the turn finalized:
            // the just-finished bubble already shows this exact text, so a
            // fresh bubble here would render the reply twice (live-only
            // duplicate; history stays clean).
            if (message.textSnapshot === true && !state.isStreaming
                && state.lastFinishedText && block.text === state.lastFinishedText) continue;
            state.currentMsgEl = createAssistantBubble();
          }
          settleThinkingCards();
          if (message.textSnapshot === true) state.currentTextContent = block.text;
          else if (isCodexCli(state.currentCli)) {
            // A duplicated WS frame appends the same block twice; codex blocks
            // are complete items, so an exact repeat of a long block at the
            // current tail is a replay artifact, not new content.
            if (block.text.length >= 16
                && (state.currentTextContent || '').endsWith(block.text)) continue;
            state.currentTextContent += block.text;
          }
          else if (!state.currentTextContent) state.currentTextContent = block.text;
          host.renderCurrentText?.();
          host.maybeScrollToBottom?.();
        } else if (block.type === 'tool_use' && block.id) {
          if (!state.currentMsgEl && !state.isStreaming
              && (lateFinishedTextSnapshot || state.lastFinishedToolIds?.has(block.id))) {
            continue;
          }
          host.tokenRate?.noteOutputBoundary?.();
          if (!state.currentMsgEl) state.currentMsgEl = createAssistantBubble();
          if (block.name !== 'Thinking') settleThinkingCards();
          // ACP 等适配器可直接发工具快照；流式事件或历史回放已建卡时，按调用 ID 复用。
          let tool = findCurrentToolCardById(block.id);
          if (!tool) {
            const card = historyView.createToolCard(block.name || 'Tool', block.id);
            tool = {
              card, inputJson: block.input ? JSON.stringify(block.input) : '',
              name: block.name || 'Tool', id: block.id,
              startedAt: Date.now(),
            };
            state.currentToolCards.set(`id:${block.id}`, tool);
            historyView.appendToolCard(state.currentMsgEl.querySelector('.msg-content'), card);
          } else if (block.input) tool.inputJson = JSON.stringify(block.input);
          updateToolInput(tool);
          host.maybeScrollToBottom?.();
        }
      }
    }

    // Token-level delta sidecar from the provider proxy (see server.js onDelta).
    // Claude already emits the same text/tool deltas through native stream-json,
    // so consuming this sidecar too would render every fragment twice. Codex and
    // OpenCode use the sidecar to render upstream deltas incrementally —
    // text streams token-by-token, reasoning shows live, tools update as they
    // run — instead of everything appearing at once at item.completed. This
    // mirrors opencode's part-stream model. Deltas are pure UX; the authoritative
    // blocks still arrive via finalizeAssistantMsg, which will overwrite/complete
    // whatever these deltas previewed.
    // Reasoning is a measured span like any tool: startedAt at the first
    // reasoning delta, endedAt the moment reasoning stops — the next text/tool
    // delta, a tool result, or the turn's result. Without the end stamp the
    // Thinking segment could never enter the wall-clock trajectory, so think
    // time was missing from every live strip.
    function settleThinkingCards() {
      const at = Date.now();
      for (const tool of state.currentToolCards.values()) {
        if (tool && tool.name === 'Thinking' && tool.startedAt && !tool.endedAt) {
          tool.endedAt = at;
          historyView.addToolResult?.(tool, '', false);
        }
      }
    }

    function handlePartDelta(message) {
      if (state.currentCli === 'claude') return;
      const d = message && message.delta;
      if (!d) return;
      const live = runTurnTransition(lc => lc.onLiveOutput({
        source: 'live_stream',
        turnId: message.turnId,
      }));
      if (live?.effects.wasCancelling) return;
      if (!state.currentMsgEl) state.currentMsgEl = createAssistantBubble();
      liveUi.hideThinking?.();
      applyLifecycleUi(live);
      if (d.type === 'text' && d.text) {
        settleThinkingCards();
        state.currentTextContent = (state.currentTextContent || '') + d.text;
        host.renderCurrentText?.();
        host.maybeScrollToBottom?.();
      } else if (d.type === 'reasoning' && d.text) {
        // Reasoning streams into a dedicated "Thinking" tool card keyed by a
        // stable sidecar id, accumulating verbatim — readable live, not as JSON.
        const rid = `sidecar-reasoning-${message.sessionId || ''}`;
        let tool = state.currentToolCards.get(`id:${rid}`);
        if (!tool) {
          const card = historyView.createToolCard('Thinking', rid);
          tool = { card, inputJson: '{}', name: 'Thinking', id: rid, reasoning: '', startedAt: Date.now() };
          state.currentToolCards.set(`id:${rid}`, tool);
          historyView.appendToolCard(state.currentMsgEl.querySelector('.msg-content'), card);
        }
        host.tokenRate?.noteChunk(d.text);
        tool.reasoning = (tool.reasoning || '') + d.text;
        tool.inputJson = JSON.stringify({ text: tool.reasoning });
        updateToolInput(tool);
        host.maybeScrollToBottom?.();
      } else if (d.type === 'tool' && d.tool && d.toolId) {
        settleThinkingCards();
        let tool = findCurrentToolCardById(d.toolId);
        if (!tool) {
          const card = historyView.createToolCard(d.tool.name || 'Tool', d.toolId);
          tool = { card, inputJson: '{}', name: d.tool.name || 'Tool', id: d.toolId, args: '', startedAt: Date.now() };
          state.currentToolCards.set(`id:${d.toolId}`, tool);
          historyView.appendToolCard(state.currentMsgEl.querySelector('.msg-content'), card);
        }
        // Tool arguments arrive in fragments (like codex function_call_arguments);
        // accumulate and surface what's parsed so far.
        host.tokenRate?.noteChunk(d.tool.arguments || '');
        tool.args = (tool.args || '') + (d.tool.arguments || '');
        try { tool.inputJson = JSON.stringify(JSON.parse(tool.args)); }
        catch (_) { tool.inputJson = JSON.stringify({ arguments: tool.args }); }
        updateToolInput(tool);
        host.maybeScrollToBottom?.();
      }
    }

    // 轮末空壳判定。`message_start` 一到就无条件建气泡，紧接着带 usage 的首帧会挂上
    // 用量行，自动选线还会提前挂「由 X 产出」的归属行 —— 一个字都还没到，框、用量、
    // 归属就已经齐了。若这一轮随后被上游限额/接口错误打断（走 error 分支的
    // `finishStreaming()`，而不是 result），气泡里永远不会有正文，留下的就是只剩两行
    // 装饰的空框；换一次线多留一个，刷新才消失（没有正文＝没有落库记录）。
    //
    // 装饰节点一律不算正文：用量行、归属行（两种形态）、流尾、时间行。实质内容是
    // 工具卡片、thinking 块、以及渲染出来的文本 —— **只有工具调用、没有文字的回合是
    // 合法的**，所以绝不能只看文本为空就删。
    const DECORATIVE_ONLY = [
      'msg-usage', 'msg-model-attribution', 'msg-model-attribution-row',
      'msg-stream-tail', 'msg-timing', 'turn-progress-live', 'turn-explain-settled-row',
    ];
    // 容器自身的直接文本（不含子元素的）。浏览器走文本节点，诊断 harness 的假 DOM
    // 只有 children + _text 两样，所以两种形态都要认 —— 否则守卫在 harness 里走的是
    // 另一条判定路径，回归测试就测不到线上真正跑的那条。
    function ownText(content) {
      if (content.childNodes) {
        return Array.from(content.childNodes)
          .filter(node => node.nodeType === 3)
          .map(node => String(node.textContent || '')).join('');
      }
      return String(content._text || '');
    }
    function bubbleHasSubstance(bubble) {
      const content = bubble?.querySelector?.('.msg-content');
      if (!content) return true; // 结构不认识就别动它
      for (const child of Array.from(content.children || [])) {
        const cls = child.classList;
        if (cls && DECORATIVE_ONLY.some(name => cls.contains(name))) continue;
        // `renderCurrentText` 会建一个 markdown 容器，哪怕本轮一个字都没有；空容器
        // 本身不是产出。只对这一个已知的空壳容器放行，其余任何元素（工具卡片、
        // thinking、图片、附件…）一律算产出 —— 宁可少删，不可误删。
        if (cls && cls.contains('message-markdown')
            && !String(child.textContent || '').trim()
            && !child.querySelector?.('.tool-card')) continue;
        return true;
      }
      return ownText(content).trim() !== '';
    }
    function discardAttemptBubble() {
      const bubble = state.currentMsgEl;
      // 已落库或已被认领的气泡绝不删除；只丢弃本轮尚未落盘的失败 attempt 临时气泡
      // （如上游 CLI 在失败切线前把 429/502 文本当普通 assistant 帧吐出）。
      if (bubble && !bubble.dataset?.msgId && !bubble.dataset?.clientMsgId) {
        bubble.remove();
      }
      state.currentMsgEl = null;
      state.currentTextContent = '';
      state.currentToolCards = new Map();
      state.hasTurnProgress = false;
      state.liveStreamUsage = null;
    }

    function dropEmptyTurnBubble() {
      const bubble = state.currentMsgEl;
      if (!bubble) return;
      // 已落库（正式 id）或已被认领（client id）的气泡不属于「本轮空壳」，交给
      // 既有的历史/认领路径处理，这里一律不碰。
      if (bubble.dataset?.msgId || bubble.dataset?.clientMsgId) return;
      if (state.currentTextContent) return;
      if (state.currentToolCards?.size) return;
      if (bubbleHasSubstance(bubble)) return;
      bubble.remove();
      state.currentMsgEl = null;
    }

    function finishStreaming() {
      liveUi.hideThinking();
      state.liveStreamUsage = null;
      dropEmptyTurnBubble();
      if (state.currentMsgEl) {
        settleThinkingCards();
        // 底部状态行（点 · 进度 · 归属）只属于生成中；归属由 result 挂回时间行。
        liveUi.removeStreamTail?.(state.currentMsgEl);
        state.currentMsgEl.querySelector('.streaming-dot')?.classList.remove('streaming-dot');
        const msgContent = state.currentMsgEl.querySelector('.msg-content');
        msgContent?.classList.remove('streaming-dot');
        historyView.refreshToolSummary?.(msgContent);
        const hasFinalText = !!String(state.currentTextContent || '').trim();
        const settledTools = Array.from(state.currentToolCards?.values?.() || []).map(tool => {
          let input;
          if (tool?.inputJson) {
            try { input = JSON.parse(tool.inputJson); } catch (_) {}
          }
          return {
            id: tool?.id,
            name: tool?.name,
            reasoning: tool?.reasoning,
            input,
            startedAt: tool?.startedAt,
            endedAt: tool?.endedAt,
            isError: !!tool?.isError,
          };
        });
        // 正文已落定时收起临时步骤进度，同时保留执行过程摘要卡（含「说人话」按钮）。
        if (hasFinalText) {
          historyView.removeStepsProgress?.(msgContent);
        }
        try { host.renderCurrentText?.(true); }
        catch (error) {
          host.warn?.('Failed to render final assistant text');
          host.debug?.('event', 'render final failed [redacted]');
        }
        historyView.settleTurnProgress?.(msgContent, hasFinalText, settledTools);
        if (hasFinalText && msgContent && !msgContent.querySelector?.('.turn-progress-live')) {
          historyView.ensureSettledExplainBar?.(msgContent);
        }
      }
      state.hasTurnProgress = false;
      // Remember what the finalized bubble shows so a late/replayed snapshot of
      // this same text can be recognized as a duplicate instead of opening a
      // second bubble (cleared when the next turn starts streaming).
      state.lastFinishedText = state.currentTextContent || state.lastFinishedText || '';
      const finishedToolIds = new Set();
      for (const tool of state.currentToolCards.values()) {
        if (tool && tool.id) finishedToolIds.add(tool.id);
      }
      if (finishedToolIds.size) state.lastFinishedToolIds = finishedToolIds;
      state.currentMsgEl = null;
      state.currentTextContent = '';
      state.currentToolCards = new Map();
      host.rearmUnread?.();
      host.maybeScrollToBottom?.();
    }

    return Object.freeze({
      beginGeneration,
      invalidateGeneration,
      dropStaleUserInput,
      currentGeneration: () => generation,
      handleEvent,
      handleStreamEvent,
      handleToolResult,
      finalizeAssistantMsg,
      finishStreaming,
      adoptStreamingBubble,
    });
  }

  const api = Object.freeze({
    createEventController,
    isRecoverableCodexReconnectErrorText,
    formatAutoRouteNote,
    formatProgressHeartbeat,
    taskAwareCompletionVoice,
  });
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  global.MultiCCChatEventController = api;
})(typeof window !== 'undefined' ? window : globalThis);
