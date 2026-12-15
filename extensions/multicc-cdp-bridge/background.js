// MultiCC CDP Bridge — Manifest V3 Service Worker
// Connects outbound to local multicc-cdpd (/bridge/<token>) and dispatches
// standard CDP JSON-RPC commands via chrome.debugger and chrome.tabs.

const STORAGE_KEY = "multiccBridgeConfig";
const KEEPALIVE_ALARM = "multicc-bridge-keepalive";
const CDP_PROTOCOL_VERSION = "1.3";
const INITIAL_BACKOFF_MS = 1000;
const MAX_BACKOFF_MS = 30000;

let ws = null;
let state = "disconnected"; // "disconnected" | "connecting" | "connected"
let lastError = null;
let backoffMs = INITIAL_BACKOFF_MS;
let reconnectTimer = null;
let keepaliveTimer = null;
let discoverTargets = false;
let sessionSeq = 0;

// Bidirectional mapping between CDP sessionId and Chrome tabId.
const sessionToTab = new Map();
const tabToSession = new Map();

function defaultConfig() {
  return {
    host: "127.0.0.1",
    port: "",
    token: "",
    autoConnect: false,
  };
}

async function loadConfig() {
  const stored = await chrome.storage.local.get(STORAGE_KEY);
  return { ...defaultConfig(), ...(stored[STORAGE_KEY] || {}) };
}

async function saveConfig(partial) {
  const current = await loadConfig();
  const next = { ...current, ...partial };
  await chrome.storage.local.set({ [STORAGE_KEY]: next });
  return next;
}

function parseTabId(targetId) {
  if (typeof targetId === "number" && Number.isInteger(targetId)) {
    return targetId;
  }
  if (typeof targetId !== "string") {
    return null;
  }
  const trimmed = targetId.trim();
  const raw = trimmed.startsWith("tab-") ? trimmed.slice(4) : trimmed;
  if (!/^\d+$/.test(raw)) {
    return null;
  }
  const id = Number.parseInt(raw, 10);
  return Number.isSafeInteger(id) ? id : null;
}

function targetIdFor(tabId) {
  return `tab-${tabId}`;
}

function detectBrowserProduct() {
  const ua = typeof navigator !== "undefined" ? navigator.userAgent || "" : "";
  const match = ua.match(/(Edg|Chrome|Chromium)\/([\d.]+)/);
  if (match) {
    return `${match[1]}/${match[2]}`;
  }
  return "Chrome/unknown";
}

function buildBridgeUrl(config) {
  const host = (config.host || "127.0.0.1").trim() || "127.0.0.1";
  const port = String(config.port || "").trim();
  const token = String(config.token || "").trim();
  if (!port || !token) {
    return null;
  }
  const manifest = chrome.runtime.getManifest();
  const params = new URLSearchParams({
    client: "multicc-cdp-bridge",
    version: manifest.version || "0.1.0",
    browser: detectBrowserProduct(),
    extensionId: chrome.runtime.id || "",
  });
  return `ws://${host}:${port}/bridge/${encodeURIComponent(token)}?${params.toString()}`;
}

function sendJson(payload) {
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify(payload));
  }
}

function updateBadge() {
  if (state === "connected") {
    const count = sessionToTab.size;
    chrome.action.setBadgeText({ text: count > 0 ? String(count) : "ON" }).catch(() => {});
    chrome.action.setBadgeBackgroundColor({ color: "#16a34a" }).catch(() => {});
  } else if (state === "connecting") {
    chrome.action.setBadgeText({ text: "..." }).catch(() => {});
    chrome.action.setBadgeBackgroundColor({ color: "#d97706" }).catch(() => {});
  } else {
    chrome.action.setBadgeText({ text: "" }).catch(() => {});
  }
}

function clearTimers() {
  if (reconnectTimer !== null) {
    clearTimeout(reconnectTimer);
    reconnectTimer = null;
  }
  if (keepaliveTimer !== null) {
    clearInterval(keepaliveTimer);
    keepaliveTimer = null;
  }
}

async function detachAllTabs() {
  const entries = Array.from(sessionToTab.entries());
  sessionToTab.clear();
  tabToSession.clear();
  for (const [, tabId] of entries) {
    try {
      await chrome.debugger.detach({ tabId });
    } catch {
      // Tab may already be closed or detached.
    }
  }
  updateBadge();
}

async function ensureKeepaliveAlarm(enabled) {
  try {
    if (enabled) {
      await chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 0.5 });
    } else {
      await chrome.alarms.clear(KEEPALIVE_ALARM);
    }
  } catch {
    // Ignore alarm API errors during shutdown.
  }
}

async function connect() {
  clearTimers();
  const config = await loadConfig();
  const url = buildBridgeUrl(config);
  if (!url) {
    state = "disconnected";
    lastError = "Port and token are required.";
    updateBadge();
    return;
  }

  if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) {
    try {
      ws.close(1000, "reconnecting");
    } catch {
      // Ignore close error.
    }
    ws = null;
  }

  state = "connecting";
  lastError = null;
  updateBadge();
  await ensureKeepaliveAlarm(true);

  let socket;
  try {
    socket = new WebSocket(url);
  } catch (err) {
    state = "disconnected";
    lastError = err && err.message ? err.message : String(err);
    updateBadge();
    scheduleReconnect();
    return;
  }

  ws = socket;

  socket.onopen = () => {
    if (ws !== socket) {
      socket.close(1000, "superseded");
      return;
    }
    state = "connected";
    lastError = null;
    backoffMs = INITIAL_BACKOFF_MS;
    updateBadge();

    // Keep the MV3 service worker awake while the bridge socket is active.
    keepaliveTimer = setInterval(() => {
      if (ws === socket && socket.readyState === WebSocket.OPEN) {
        chrome.runtime.getPlatformInfo().catch(() => {});
      }
    }, 20000);
  };

  socket.onmessage = (event) => {
    if (ws !== socket) {
      return;
    }
    handleIncomingFrame(event.data).catch((err) => {
      console.error("[multicc-cdp-bridge] unhandled dispatch error:", err);
    });
  };

  socket.onerror = () => {
    if (ws !== socket) {
      return;
    }
    lastError = "WebSocket error connecting to multicc-cdpd (check port, token, and daemon status).";
  };

  socket.onclose = async (event) => {
    if (ws !== socket) {
      return;
    }
    ws = null;
    clearTimers();
    state = "disconnected";
    if (event.code !== 1000 && !lastError) {
      lastError = event.reason
        ? `Disconnected (${event.code}): ${event.reason}`
        : `Disconnected (code ${event.code})`;
    }
    await detachAllTabs();
    updateBadge();

    const latest = await loadConfig();
    if (latest.autoConnect) {
      scheduleReconnect();
    } else {
      await ensureKeepaliveAlarm(false);
    }
  };
}

function scheduleReconnect() {
  if (reconnectTimer !== null) {
    return;
  }
  const delay = backoffMs;
  backoffMs = Math.min(backoffMs * 2, MAX_BACKOFF_MS);
  reconnectTimer = setTimeout(async () => {
    reconnectTimer = null;
    const config = await loadConfig();
    if (config.autoConnect && state === "disconnected") {
      await connect();
    }
  }, delay);
}

async function disconnect() {
  await saveConfig({ autoConnect: false });
  clearTimers();
  await ensureKeepaliveAlarm(false);
  const current = ws;
  ws = null;
  state = "disconnected";
  lastError = null;
  if (current) {
    try {
      current.close(1000, "user disconnect");
    } catch {
      // Ignore close error.
    }
  }
  await detachAllTabs();
  updateBadge();
}

function replyResult(id, result, sessionId) {
  const payload = { id, result: result ?? {} };
  if (sessionId) {
    payload.sessionId = sessionId;
  }
  sendJson(payload);
}

function replyError(id, code, message, sessionId) {
  const payload = { id, error: { code, message } };
  if (sessionId) {
    payload.sessionId = sessionId;
  }
  sendJson(payload);
}

async function handleIncomingFrame(raw) {
  let msg;
  try {
    msg = JSON.parse(typeof raw === "string" ? raw : String(raw));
  } catch {
    return;
  }
  if (!msg || typeof msg !== "object" || typeof msg.method !== "string") {
    return;
  }
  const { id, method, params = {}, sessionId } = msg;

  // Session-scoped CDP commands -> chrome.debugger.sendCommand
  if (typeof sessionId === "string" && sessionId.length > 0) {
    const tabId = sessionToTab.get(sessionId);
    if (tabId === undefined) {
      if (id !== undefined) {
        replyError(id, -32001, "Session with given id not found.", sessionId);
      }
      return;
    }
    if (method === "Target.detachFromTarget") {
      await detachSession(sessionId, tabId);
      if (id !== undefined) {
        replyResult(id, {}, sessionId);
      }
      return;
    }
    try {
      const result = await chrome.debugger.sendCommand({ tabId }, method, params);
      if (id !== undefined) {
        replyResult(id, result ?? {}, sessionId);
      }
    } catch (err) {
      if (id !== undefined) {
        replyError(id, -32000, err && err.message ? err.message : String(err), sessionId);
      }
    }
    return;
  }

  // Browser-level CDP commands
  try {
    switch (method) {
      case "Browser.getVersion": {
        const ua = typeof navigator !== "undefined" ? navigator.userAgent || "" : "";
        replyResult(id, {
          protocolVersion: CDP_PROTOCOL_VERSION,
          product: detectBrowserProduct(),
          revision: "multicc-cdp-bridge",
          userAgent: ua,
          jsVersion: "",
        });
        return;
      }

      case "Target.setDiscoverTargets": {
        discoverTargets = Boolean(params.discover);
        replyResult(id, {});
        return;
      }

      case "Target.attachToBrowserTarget": {
        // Returning -32601 signals multicc-cdpd to use shared lane mode while keeping
        // per-session event isolation and target leasing intact.
        replyError(
          id,
          -32601,
          "Target.attachToBrowserTarget is not supported by multicc-cdp-bridge"
        );
        return;
      }

      case "Target.getTargets": {
        const tabs = await chrome.tabs.query({});
        const targetInfos = tabs
          .filter((tab) => typeof tab.id === "number")
          .map((tab) => ({
            targetId: targetIdFor(tab.id),
            type: "page",
            title: tab.title || "",
            url: tab.url || tab.pendingUrl || "",
            attached: tabToSession.has(tab.id),
            canAccessOpener: false,
            browserContextId: String(tab.windowId ?? 0),
          }));
        replyResult(id, { targetInfos });
        return;
      }

      case "Target.createTarget": {
        const url = typeof params.url === "string" && params.url.length > 0 ? params.url : "about:blank";
        const tab = await chrome.tabs.create({
          url,
          active: params.background ? false : true,
        });
        if (typeof tab.id !== "number") {
          replyError(id, -32000, "Failed to create tab");
          return;
        }
        replyResult(id, { targetId: targetIdFor(tab.id) });
        return;
      }

      case "Target.closeTarget": {
        const tabId = parseTabId(params.targetId);
        if (tabId === null) {
          replyError(id, -32602, `Invalid targetId: ${params.targetId}`);
          return;
        }
        const existingSession = tabToSession.get(tabId);
        if (existingSession) {
          await detachSession(existingSession, tabId);
        }
        try {
          await chrome.tabs.remove(tabId);
          replyResult(id, { success: true });
        } catch (err) {
          replyError(id, -32000, err && err.message ? err.message : String(err));
        }
        return;
      }

      case "Target.activateTarget": {
        const tabId = parseTabId(params.targetId);
        if (tabId === null) {
          replyError(id, -32602, `Invalid targetId: ${params.targetId}`);
          return;
        }
        const tab = await chrome.tabs.update(tabId, { active: true });
        if (tab && typeof tab.windowId === "number") {
          await chrome.windows.update(tab.windowId, { focused: true }).catch(() => {});
        }
        replyResult(id, {});
        return;
      }

      case "Target.attachToTarget": {
        const tabId = parseTabId(params.targetId);
        if (tabId === null) {
          replyError(id, -32602, `Invalid targetId: ${params.targetId}`);
          return;
        }
        let sid = tabToSession.get(tabId);
        if (!sid) {
          await chrome.debugger.attach({ tabId }, CDP_PROTOCOL_VERSION);
          sessionSeq += 1;
          sid = `ext-${tabId}-${sessionSeq}`;
          sessionToTab.set(sid, tabId);
          tabToSession.set(tabId, sid);
          updateBadge();
        }
        replyResult(id, { sessionId: sid });
        return;
      }

      case "Target.detachFromTarget": {
        let sid = typeof params.sessionId === "string" ? params.sessionId : null;
        let tabId = sid ? sessionToTab.get(sid) : parseTabId(params.targetId);
        if (!sid && tabId != null) {
          sid = tabToSession.get(tabId) || null;
        }
        if (sid && tabId != null) {
          await detachSession(sid, tabId);
        }
        replyResult(id, {});
        return;
      }

      default: {
        replyError(id, -32601, `Method not supported by multicc-cdp-bridge: ${method}`);
      }
    }
  } catch (err) {
    if (id !== undefined) {
      replyError(id, -32000, err && err.message ? err.message : String(err));
    }
  }
}

async function detachSession(sessionId, tabId) {
  const removed = sessionToTab.delete(sessionId);
  if (tabToSession.get(tabId) === sessionId) {
    tabToSession.delete(tabId);
  }
  try {
    await chrome.debugger.detach({ tabId });
  } catch {
    // Already detached or tab closed.
  }
  updateBadge();
  if (removed) {
    sendJson({
      method: "Target.detachedFromTarget",
      params: { sessionId, targetId: targetIdFor(tabId) },
    });
  }
}

// Stream CDP events from attached tabs back to multicc-cdpd.
chrome.debugger.onEvent.addListener((source, method, params) => {
  if (!source || typeof source.tabId !== "number") {
    return;
  }
  const sessionId = tabToSession.get(source.tabId);
  if (!sessionId) {
    return;
  }
  sendJson({
    sessionId,
    method,
    params: params || {},
  });
});

// Handle external debugger detach (e.g. user clicked Cancel on Chrome's infobar).
chrome.debugger.onDetach.addListener((source, reason) => {
  if (!source || typeof source.tabId !== "number") {
    return;
  }
  const sessionId = tabToSession.get(source.tabId);
  if (!sessionId) {
    return;
  }
  tabToSession.delete(source.tabId);
  sessionToTab.delete(sessionId);
  updateBadge();
  sendJson({
    method: "Target.detachedFromTarget",
    params: {
      sessionId,
      targetId: targetIdFor(source.tabId),
      reason: reason || "detached",
    },
  });
});

// Notify multicc-cdpd when tabs close so target leases are released immediately.
chrome.tabs.onRemoved.addListener((tabId) => {
  const sessionId = tabToSession.get(tabId);
  if (sessionId) {
    tabToSession.delete(tabId);
    sessionToTab.delete(sessionId);
    updateBadge();
    sendJson({
      method: "Target.detachedFromTarget",
      params: { sessionId, targetId: targetIdFor(tabId), reason: "target_closed" },
    });
  }
  if (discoverTargets || state === "connected") {
    sendJson({
      method: "Target.targetDestroyed",
      params: { targetId: targetIdFor(tabId) },
    });
  }
});

// Keepalive alarm wakes up the MV3 worker and reconnects if dropped.
chrome.alarms.onAlarm.addListener(async (alarm) => {
  if (alarm.name !== KEEPALIVE_ALARM) {
    return;
  }
  const config = await loadConfig();
  if (!config.autoConnect) {
    await ensureKeepaliveAlarm(false);
    return;
  }
  if (state === "disconnected") {
    await connect();
  }
});

// Auto-connect on browser startup / extension reload if enabled.
async function boot() {
  const config = await loadConfig();
  updateBadge();
  if (config.autoConnect && config.port && config.token) {
    await connect();
  }
}

chrome.runtime.onStartup.addListener(() => {
  boot().catch(() => {});
});

chrome.runtime.onInstalled.addListener(() => {
  boot().catch(() => {});
});

// Popup RPC handler.
chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
  (async () => {
    const type = message && message.type;
    if (type === "getStatus") {
      const config = await loadConfig();
      sendResponse({
        ok: true,
        state,
        attachedCount: sessionToTab.size,
        lastError,
        config,
        bridgeUrl: buildBridgeUrl(config),
      });
      return;
    }
    if (type === "connect") {
      const config = await saveConfig({
        host: (message.host || "127.0.0.1").trim() || "127.0.0.1",
        port: String(message.port || "").trim(),
        token: String(message.token || "").trim(),
        autoConnect: true,
      });
      backoffMs = INITIAL_BACKOFF_MS;
      await connect();
      sendResponse({
        ok: true,
        state,
        attachedCount: sessionToTab.size,
        lastError,
        config,
      });
      return;
    }
    if (type === "disconnect") {
      await disconnect();
      const config = await loadConfig();
      sendResponse({
        ok: true,
        state,
        attachedCount: sessionToTab.size,
        lastError,
        config,
      });
      return;
    }
    sendResponse({ ok: false, error: `Unknown message type: ${type}` });
  })().catch((err) => {
    sendResponse({ ok: false, error: err && err.message ? err.message : String(err) });
  });
  return true;
});

boot().catch(() => {});
