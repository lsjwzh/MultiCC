// MultiCC CDP Bridge — Popup Controller

const form = document.getElementById("bridgeForm");
const portInput = document.getElementById("portInput");
const tokenInput = document.getElementById("tokenInput");
const connectBtn = document.getElementById("connectBtn");
const disconnectBtn = document.getElementById("disconnectBtn");
const statusBadge = document.getElementById("statusBadge");
const statusText = document.getElementById("statusText");
const attachedCountEl = document.getElementById("attachedCount");
const errorBox = document.getElementById("errorBox");

function tryExtractFromWsUrl(raw) {
  const trimmed = String(raw || "").trim();
  const match = trimmed.match(/^wss?:\/\/[^/:]+:(\d+)\/(?:bridge|cdp)\/([^/?#]+)/i);
  if (!match) {
    return null;
  }
  return { port: match[1], token: decodeURIComponent(match[2]) };
}

function renderStatus(res) {
  if (!res || !res.ok) {
    showError((res && res.error) || "Unable to reach background worker.");
    return;
  }
  const state = res.state || "disconnected";
  statusBadge.className = `badge ${state}`;
  statusText.textContent =
    state === "connected"
      ? "Connected"
      : state === "connecting"
        ? "Connecting..."
        : "Disconnected";
  attachedCountEl.textContent = String(res.attachedCount || 0);
  disconnectBtn.disabled = state === "disconnected" && !(res.config && res.config.autoConnect);

  if (res.lastError) {
    showError(res.lastError);
  } else {
    hideError();
  }
}

function showError(msg) {
  errorBox.textContent = msg;
  errorBox.style.display = "block";
}

function hideError() {
  errorBox.textContent = "";
  errorBox.style.display = "none";
}

async function refresh(populateInputs) {
  try {
    const res = await chrome.runtime.sendMessage({ type: "getStatus" });
    if (populateInputs && res && res.config) {
      if (res.config.port) {
        portInput.value = res.config.port;
      }
      if (res.config.token) {
        tokenInput.value = res.config.token;
      }
    }
    renderStatus(res);
  } catch (err) {
    showError(err && err.message ? err.message : String(err));
  }
}

tokenInput.addEventListener("input", () => {
  const parsed = tryExtractFromWsUrl(tokenInput.value);
  if (parsed) {
    portInput.value = parsed.port;
    tokenInput.value = parsed.token;
  }
});

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  hideError();
  const parsed = tryExtractFromWsUrl(tokenInput.value);
  const port = (parsed ? parsed.port : portInput.value).trim();
  const token = (parsed ? parsed.token : tokenInput.value).trim();
  if (!/^\d+$/.test(port) || Number(port) <= 0 || Number(port) > 65535) {
    showError("Please enter a valid local port number (1-65535).");
    return;
  }
  if (!token) {
    showError("Please enter the token from `multicc-cdpd status`.");
    return;
  }
  portInput.value = port;
  tokenInput.value = token;
  connectBtn.disabled = true;
  try {
    const res = await chrome.runtime.sendMessage({
      type: "connect",
      host: "127.0.0.1",
      port,
      token,
    });
    renderStatus(res);
  } catch (err) {
    showError(err && err.message ? err.message : String(err));
  } finally {
    connectBtn.disabled = false;
  }
});

disconnectBtn.addEventListener("click", async () => {
  hideError();
  try {
    const res = await chrome.runtime.sendMessage({ type: "disconnect" });
    renderStatus(res);
  } catch (err) {
    showError(err && err.message ? err.message : String(err));
  }
});

refresh(true);
setInterval(() => refresh(false), 1500);
