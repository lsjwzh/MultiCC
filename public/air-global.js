'use strict';

// Inline macOS unlock-password setup and shared Agent install status inside
// Settings -> Computer and power (#settings-power-controls). Only server-confirmed
// state is displayed, and saved credentials survive disabling either switch.
(function initAirGlobal(root) {
  if (!root || !root.document) return;
  const document = root.document;
  const el = id => document.getElementById(id);
  const make = (tag, text, className) => {
    const value = document.createElement(tag);
    if (text != null) value.textContent = text;
    if (className) value.className = className;
    return value;
  };

  let context = null;
  let hostNode = null;
  let powerState = null;
  let powerBusy = false;
  let pendingPowerAction = null;
  let pendingSetup = null;
  let mounted = false;

  const permissions = () => root.MultiCCAirAgentPermissions;
  const checkAgentPermissions = autoOpen => permissions()?.show(context.api, autoOpen);

  function buildControls() {
    const localSetup = make('aside', null, 'air-global-local-setup');
    localSetup.id = 'air-global-local-setup';
    localSetup.hidden = true;
    localSetup.tabIndex = -1;
    const localAddress = make('code');
    localAddress.id = 'air-global-local-address';
    localSetup.append(make('strong', t('airGlobalUnlockLocalTitle')), localAddress);

    const unlockPanel = make('div', null, 'air-global-unlock-panel');
    unlockPanel.id = 'air-global-unlock-panel';
    unlockPanel.hidden = true;

    const unlockBlock = make('div', null, 'air-global-block');
    unlockBlock.id = 'air-global-unlock-block';
    unlockBlock.hidden = true;
    const pwInput = make('input');
    pwInput.type = 'password';
    pwInput.id = 'air-global-unlock-password';
    pwInput.placeholder = t('airGlobalUnlockPlaceholder');
    pwInput.setAttribute('aria-label', pwInput.placeholder);
    pwInput.autocomplete = 'off';
    pwInput.onkeydown = (event) => { if (event.key === 'Enter') void saveUnlockPassword(); };
    const saveBtn = make('button', t('airGlobalUnlockSave'));
    saveBtn.type = 'button';
    saveBtn.id = 'air-global-unlock-save';
    saveBtn.onclick = () => { void saveUnlockPassword(); };
    const cancel = make('button', t('airGlobalUnlockCancel'));
    cancel.type = 'button';
    cancel.id = 'air-global-unlock-cancel';
    cancel.onclick = cancelPassword;
    const unlockRow = make('div', null, 'air-global-foot');
    unlockRow.append(pwInput, saveBtn, cancel);
    unlockBlock.append(unlockRow);

    const unlockStatus = make('span', '', 'air-global-status');
    unlockStatus.id = 'air-global-unlock-status';
    unlockStatus.setAttribute('role', 'status');
    const authorizeBtn = make('button', t('airGlobalUnlockAuthorize'));
    authorizeBtn.type = 'button';
    authorizeBtn.id = 'air-global-unlock-authorize';
    authorizeBtn.hidden = true;
    authorizeBtn.onclick = () => { void authorizeUnlockPassword(); };
    const change = make('button');
    change.type = 'button';
    change.id = 'air-global-unlock-change';
    change.hidden = true;
    change.setAttribute('aria-controls', unlockBlock.id);
    change.onclick = () => requestPassword('change');
    const forget = make('button', t('airGlobalUnlockForget'));
    forget.type = 'button';
    forget.id = 'air-global-unlock-forget';
    forget.hidden = true;
    forget.onclick = () => { void forgetPassword(); };
    const unlockFoot = make('div', null, 'air-global-foot');
    unlockFoot.append(unlockStatus, authorizeBtn, change, forget);
    unlockPanel.append(unlockBlock, unlockFoot);

    // Multiple MultiCC copies on the same Mac share one Agent: surface ownership,
    // replacement, or legacy-installer warnings here only when applicable.
    const agentInstall = make('div', null, 'air-global-agent-install');
    agentInstall.id = 'air-global-agent-install';
    agentInstall.hidden = true;
    const agentInstallText = make('div');
    agentInstallText.id = 'air-global-agent-install-text';
    const agentReplace = make('button', t('airGlobalAgentReplace'));
    agentReplace.type = 'button';
    agentReplace.id = 'air-global-agent-replace';
    agentReplace.hidden = true;
    agentReplace.onclick = () => { void replaceAgent(); };
    const agentInstallFoot = make('div', null, 'air-global-foot');
    agentInstallFoot.append(agentReplace);
    agentInstall.append(agentInstallText, agentInstallFoot);

    return { localSetup, unlockPanel, agentInstall };
  }

  function ensureMounted(targetHost) {
    const host = targetHost || hostNode || el('settings-power-controls');
    if (!host) return false;
    hostNode = host;
    const existingLocal = el('air-global-local-setup');
    const existingUnlock = el('air-global-unlock-panel');
    const existingAgent = el('air-global-agent-install');
    const nodes = (existingLocal && existingUnlock && existingAgent)
      ? { localSetup: existingLocal, unlockPanel: existingUnlock, agentInstall: existingAgent }
      : buildControls();

    if (typeof host.prepend === 'function' && nodes.localSetup.parentElement !== host) {
      host.prepend(nodes.localSetup);
    } else if (!nodes.localSetup.parentElement) {
      host.append(nodes.localSetup);
    }

    const unlockButton = el('air-auto-unlock');
    const unlockAnchor = unlockButton?.parentElement?.classList?.contains?.('power-setting-wrap')
      ? unlockButton.parentElement
      : unlockButton;
    if (unlockAnchor && typeof unlockAnchor.after === 'function') {
      if (unlockAnchor.nextElementSibling !== nodes.unlockPanel) unlockAnchor.after(nodes.unlockPanel);
    } else if (!nodes.unlockPanel.parentElement) {
      host.append(nodes.unlockPanel);
    }

    const remoteButton = el('air-remote-control-settings');
    if (remoteButton && typeof remoteButton.after === 'function') {
      if (remoteButton.nextElementSibling !== nodes.agentInstall) remoteButton.after(nodes.agentInstall);
    } else if (!nodes.agentInstall.parentElement) {
      host.append(nodes.agentInstall);
    }

    mounted = true;
    return true;
  }

  function setPowerBusy(busy) {
    powerBusy = busy;
    for (const id of ['unlock-save', 'unlock-authorize', 'unlock-change', 'unlock-forget', 'unlock-cancel']) {
      const node = el('air-global-' + id);
      if (node) node.disabled = busy;
    }
    if (!busy && powerState) paintUnlock(powerState.unlockPassword);
  }

  function paintPower(data, broadcast = true) {
    powerState = data;
    if (broadcast) root.dispatchEvent(new CustomEvent('multicc-power-changed', { detail: data }));
    if (!ensureMounted()) return;
    paintUnlock(data?.unlockPassword);
    if (pendingSetup) {
      const action = pendingSetup;
      pendingSetup = null;
      beginPowerSetup(action);
    }
  }

  async function loadPower() {
    if (powerBusy || !context) return;
    try { paintPower(await context.api('/api/settings/power')); }
    catch (_) { /* switch controls report power read errors */ }
  }

  function agentOwnerText(owner) {
    if (owner?.kind === 'source') return t('airGlobalAgentOwnerSource', { root: owner.root || '' });
    if (owner?.kind === 'desktop') return t('airGlobalAgentOwnerDesktop', { version: owner.version || '' });
    if (owner?.kind === 'package') return t('airGlobalAgentOwnerPackage', { version: owner.version || '' });
    return t('airGlobalAgentOwnerUnknown');
  }

  async function loadAgentInstall() {
    if (!context || !ensureMounted()) return;
    const box = el('air-global-agent-install');
    if (!box) return;
    let data;
    try { data = await context.api('/api/system/agent-install'); }
    catch (_) { box.hidden = true; return; }
    if (box !== el('air-global-agent-install')) return;
    const lines = [];
    const replaced = data.replaced || data.last?.replaced;
    if (replaced) lines.push(t('airGlobalAgentReplaced', { app: replaced.app }));
    const plan = data.plan || {};
    if (plan.reason === 'other-owner') lines.push(t('airGlobalAgentOtherOwner', { owner: agentOwnerText(plan.owner), build: plan.installedBuild }));
    if (plan.reason === 'installed-newer') lines.push(t('airGlobalAgentNewer', {
      owner: agentOwnerText(data.installed?.owner), installed: plan.installedBuild, shipped: plan.shippedBuild,
    }));
    if (data.last?.reason === 'signing-unavailable') lines.push(t('airGlobalAgentSigningDeferred'));
    for (const other of data.others || []) {
      if (other.legacyRules && !other.autoInstallDisabled) lines.push(t('airGlobalAgentLegacyDesktop', { version: other.version || '', app: other.app }));
    }
    el('air-global-agent-install-text').replaceChildren(...lines.map(line => make('p', line, 'air-global-desc')));
    el('air-global-agent-replace').hidden = !(plan.reason === 'other-owner' && data.local === true);
    box.hidden = !lines.length || data.applicable === false;
  }

  async function replaceAgent() {
    const button = el('air-global-agent-replace');
    if (!button || button.disabled || !context) return;
    button.disabled = true;
    try {
      const data = await context.api('/api/system/agent-install/replace', {}, 'POST');
      if (!data.ok) throw new Error(data.error || data.reason || 'replace failed');
      await loadAgentInstall();
    } catch (error) {
      el('air-global-agent-install-text').append(make('p', t('airGlobalAgentReplaceFailed', { message: error.message }), 'air-global-desc'));
    } finally { button.disabled = false; }
  }

  const AUTHORIZATION_TEXT = {
    authorized: 'airGlobalUnlockAuthorized',
    'waiting-for-user': 'airGlobalUnlockWaitAuthorize',
    'no-password': 'airGlobalUnlockNotStored',
    unavailable: 'airGlobalUnlockProbeUnknown',
  };
  const RESTART_FIXES = {
    'agent-not-executable': 'airGlobalUnlockAgentBroken',
    'agent-not-installed': 'airGlobalUnlockAgentMissing',
    'agent-update-required': 'airGlobalUnlockAgentOutdated',
  };

  function paintAuthorization(authorization) {
    const state = authorization?.state || 'unavailable';
    const restartFixesIt = !!RESTART_FIXES[authorization?.detail];
    const status = el('air-global-unlock-status');
    if (!status) return;
    status.textContent = authorization?.message || t(RESTART_FIXES[authorization?.detail]
      || AUTHORIZATION_TEXT[state] || AUTHORIZATION_TEXT.unavailable);
    status.className = 'air-global-status' + (state === 'authorized' ? ' ok' : ' err');
    const authBtn = el('air-global-unlock-authorize');
    if (authBtn) {
      authBtn.hidden = state === 'authorized' || restartFixesIt
        || powerState?.unlockPassword?.canEdit === false;
    }
  }

  function paintLocalSetup(visible) {
    const box = el('air-global-local-setup');
    const address = el('air-global-local-address');
    if (!box || !address) return;
    box.hidden = !visible;
    if (!visible || address.textContent) return;
    address.textContent = t('airGlobalUnlockLocalDefault');
    void context.api('/api/server-info').then(info => {
      const port = info?.port;
      if (Number.isInteger(port) && port > 0 && port <= 65535) {
        address.textContent = `http://127.0.0.1:${port}/air?view=settings&category=airSettingsComputer`;
      }
    }).catch(() => {});
  }

  function paintUnlock(value) {
    const panel = el('air-global-unlock-panel');
    if (!panel) return;
    const available = !!(powerState?.available && value?.available && !value.error);
    const showPanel = !!(powerState?.available && (value?.available || value?.error));
    panel.hidden = !showPanel;
    const required = !!powerState?.enabled;
    const local = value?.canEdit === true;
    const block = el('air-global-unlock-block');
    paintLocalSetup(!!powerState?.available && value?.available === true && value.canEdit === false);
    const status = el('air-global-unlock-status');
    if (!pendingPowerAction || !local) {
      let message = 'airGlobalUnlockOff';
      if (value?.error) message = 'airGlobalUnlockUnreadable';
      else if (available && !value.set) message = 'airGlobalUnlockNotStored';
      else if (required) message = 'airGlobalUnlockIncluded';
      else if (value?.enabled) message = 'airGlobalUnlockSaved';
      status.className = 'air-global-status' + (value?.error ? ' err' : value?.enabled ? ' ok' : '');
      status.textContent = t(message);
      block.hidden = true;
    }
    if (value?.authorization) paintAuthorization(value.authorization);
    const change = el('air-global-unlock-change');
    change.textContent = t(value?.set ? 'airGlobalUnlockChange' : 'airGlobalUnlockSet');
    change.hidden = !local || !available || !block.hidden;
    el('air-global-unlock-forget').hidden = !local || !value?.set || required || !!value?.enabled;
  }

  function requestPassword(action) {
    if (powerState?.unlockPassword?.canEdit !== true) {
      el('air-global-local-setup')?.focus();
      return;
    }
    pendingPowerAction = action;
    el('air-global-unlock-block').hidden = false;
    el('air-global-unlock-change').hidden = true;
    el('air-global-unlock-authorize').hidden = !powerState?.unlockPassword?.set;
    el('air-global-unlock-status').textContent = t('airGlobalUnlockNeedPassword');
    el('air-global-unlock-password').focus();
  }

  function cancelPassword() {
    if (powerBusy) return;
    pendingPowerAction = null;
    el('air-global-unlock-password').value = '';
    el('air-global-unlock-authorize').hidden = true;
    paintPower(powerState, false);
  }

  async function applyPower(action, enabled) {
    if (powerBusy || !context) return;
    if (enabled && !powerState?.unlockPassword?.set) {
      requestPassword(action);
      return;
    }
    setPowerBusy(true);
    el('air-global-unlock-status').textContent = t('airGlobalPowerWaiting');
    let failure = null;
    try {
      const path = action === 'lid' ? '/api/settings/power' : '/api/settings/power/auto-unlock';
      const result = await context.api(path, { enabled });
      paintPower(result);
      pendingPowerAction = null;
      context.notice?.(t(action === 'lid'
        ? (result.enabled ? 'airLidSleepOn' : result.systemSleepDisabled ? 'airGlobalPowerExternal' : 'airLidSleepOff')
        : (result.unlockPassword?.enabled ? 'airGlobalUnlockSaved' : 'airGlobalUnlockOff')));
    } catch (error) {
      try { paintPower(await context.api('/api/settings/power')); } catch (_) { /* keep last known state */ }
      failure = error;
      pendingPowerAction = enabled && error.code === 'unlock_authorization_required' ? action : null;
    } finally { setPowerBusy(false); }
    if (failure) {
      const msg = t('airGlobalPowerFailed', { message: failure.message });
      el('air-global-unlock-status').textContent = msg;
      el('air-global-unlock-status').className = 'air-global-status err';
      context.notice?.(msg);
      el('air-global-unlock-authorize').hidden = !pendingPowerAction || powerState?.unlockPassword?.canEdit === false;
      if (failure.code === 'unlock_permissions_required') await checkAgentPermissions(true);
    } else if (action === 'lid' && enabled && powerState?.enabled) {
      await checkAgentPermissions(true);
    }
  }

  async function finishPasswordSetup(data) {
    if (data?.authorization?.state !== 'authorized') {
      paintAuthorization(data?.authorization);
      if (data?.authorization?.state === 'permissions-required') await checkAgentPermissions(true);
      return;
    }
    const action = pendingPowerAction;
    pendingPowerAction = null;
    el('air-global-unlock-block').hidden = true;
    if (action && action !== 'change') await applyPower(action, true);
    else { await loadPower(); paintAuthorization(data.authorization); }
  }

  async function saveUnlockPassword() {
    if (powerBusy || !context) return;
    const input = el('air-global-unlock-password');
    if (!input.value) { input.focus(); return; }
    const password = input.value;
    input.value = ''; // Never retain the password in the DOM after submitting.
    setPowerBusy(true);
    el('air-global-unlock-status').textContent = t('airGlobalPowerWaiting');
    let data;
    try {
      data = await context.api('/api/settings/power/unlock-password', { password }, 'POST');
      if (powerState?.unlockPassword) powerState.unlockPassword.set = !!data.set;
    } catch (error) {
      el('air-global-unlock-status').textContent = t('airGlobalUnlockFailed', { message: error.message });
      el('air-global-unlock-status').className = 'air-global-status err';
    } finally { setPowerBusy(false); }
    if (data) await finishPasswordSetup(data);
  }

  async function authorizeUnlockPassword() {
    if (powerBusy || !context) return;
    setPowerBusy(true);
    let data;
    try { data = await context.api('/api/settings/power/unlock-password/authorize', {}); }
    catch (error) { el('air-global-unlock-status').textContent = t('airGlobalUnlockFailed', { message: error.message }); }
    finally { setPowerBusy(false); }
    if (data) await finishPasswordSetup(data);
  }

  async function forgetPassword() {
    if (powerBusy || !context) return;
    setPowerBusy(true);
    let error;
    try { await context.api('/api/settings/power/unlock-password', undefined, 'DELETE'); }
    catch (failure) { error = failure; }
    finally { setPowerBusy(false); }
    await loadPower();
    if (error) el('air-global-unlock-status').textContent = t('airGlobalUnlockFailed', { message: error.message });
  }

  function beginPowerSetup(action) {
    if (!action) return;
    if (action === 'permissions') { void checkAgentPermissions(true); return; }
    if (!powerState) { pendingSetup = action; void loadPower(); return; }
    if (!powerState.unlockPassword?.set) requestPassword(action);
    else {
      pendingPowerAction = action;
      paintAuthorization({ state: 'waiting-for-user' });
    }
  }

  function refresh() {
    if (!context || !ensureMounted()) return Promise.resolve();
    return Promise.all([loadPower(), loadAgentInstall()]);
  }

  function attach(ctx) {
    context = ctx;
    pendingPowerAction = null;
    pendingSetup = null;
    powerState = null;
    powerBusy = false;
    hostNode = ctx?.host || el('settings-power-controls');
    ensureMounted(hostNode);
    return { refresh };
  }

  root.addEventListener('multicc-power-changed', event => {
    if (mounted && !powerBusy && event.detail && event.detail !== powerState) {
      paintPower(event.detail, false);
    }
  });
  root.addEventListener('multicc-more-opened', () => {
    if (!context) return;
    ensureMounted();
    void loadAgentInstall();
    if (!powerState) void loadPower();
  });

  root.MultiCCAirGlobal = Object.freeze({
    attach,
    refresh,
    prepareSetup: action => beginPowerSetup(action),
  });
})(typeof window !== 'undefined' ? window : null);
