'use strict';

// Air「本机终端线路」cc-switch 风格多 CLI 槽位切换与卡片直达同步模块。
// 支持 Claude / Codex / Antigravity / OpenCode / ZCode / Kimi Code，
// 并为独立 OAuth 账号与虚拟组合提供经 MultiCC 本机代理（viaLocalProxy）的同步模式。
(function initAirProviderLocalCli(root) {
  if (!root || !root.document) return;
  const document = root.document;
  const t = (key, params) => (typeof root.t === 'function' ? root.t(key, params) : key);
  const make = (tag, text, className) => {
    const node = document.createElement(tag);
    if (text != null) node.textContent = text;
    if (className) node.className = className;
    return node;
  };
  const button = (text, handler, className = '') => {
    const node = make('button', text, className);
    node.type = 'button';
    node.onclick = handler;
    return node;
  };

  function providerRequiresLocalProxy(provider) {
    if (!provider) return false;
    const terminal = provider.id === `${provider.appType}-official` && !provider.officialAccountId;
    if (terminal) return false;
    if (provider.virtual) return true;
    return !provider.baseUrl && !provider.hasToken;
  }

  function compatibleLocalClisFor(provider) {
    if (!provider || provider.cliRelay) return [];
    const terminal = provider.id === `${provider.appType}-official` && !provider.officialAccountId;
    if (terminal) return [provider.appType];
    return [provider.appType, 'opencode', 'zcode', 'kimi'];
  }

  function activeLocalClisFor(localCli, provider) {
    if (!localCli || !provider || provider.cliRelay) return { direct: [], proxy: [] };
    const terminal = provider.id === `${provider.appType}-official` && !provider.officialAccountId;
    const direct = [];
    const proxy = [];
    for (const cli of ['claude', 'codex', 'opencode', 'zcode', 'kimi']) {
      const entry = localCli[cli];
      if (!entry) continue;
      let matched = false;
      if (cli === provider.appType && entry.state === 'official' && terminal) {
        matched = true;
      } else if (entry.state === 'provider' && entry.providerId === provider.id) {
        if (cli === provider.appType || !entry.providerAppType || entry.providerAppType === provider.appType) {
          matched = true;
        }
      }
      if (!matched) continue;
      if (entry.mode === 'local_proxy') proxy.push(cli);
      else direct.push(cli);
    }
    return { direct, proxy };
  }

  function localCliPath(localCli, cli) {
    const state = localCli && localCli[cli];
    if (state && state.configPath) return state.configPath;
    return {
      claude: '~/.claude/settings.json',
      codex: '~/.codex/config.toml',
      opencode: '~/.config/opencode/opencode.json',
      zcode: '~/.zcode/cli/config.json',
      kimi: '~/.kimi-code/credentials/manual.json',
      agy: '~/.gemini',
    }[cli] || '';
  }

  function renderPanel() {
    const panel = make('section', null, 'air-local-cli-panel');
    panel.id = 'air-local-cli-panel';
    const explainer = make('div', null, 'air-local-cli-explainer');
    explainer.append(
      make('strong', t('airLocalCliExplainerTitle')),
      make('p', t('airLocalCliExplainerBody')),
    );
    const head = make('div', null, 'air-local-cli-head');
    const copy = make('div');
    copy.append(make('h3', t('airLocalCliTitle')), make('p', t('airLocalCliDesc')));
    head.append(copy);
    const grid = make('div', null, 'air-local-cli-grid');
    grid.id = 'air-local-cli-grid';
    panel.append(explainer, head, grid);
    return panel;
  }

  function renderApplyControl(provider, activeClis, { cliName, onSync }) {
    const targetClis = compatibleLocalClisFor(provider);
    if (!targetClis.length) return null;
    const needsProxy = providerRequiresLocalProxy(provider);
    const apply = make('details', null, 'air-provider-apply');
    const summary = make('summary', `${t('airLocalCliApplyBtn')} ▾`);
    const menu = make('div', null, 'air-provider-apply-menu');
    const activeSet = new Set([...activeClis.direct, ...activeClis.proxy]);
    for (const cli of targetClis) {
      const isActive = activeSet.has(cli);
      const item = button('', () => {
        apply.open = false;
        void onSync(provider, { targetCli: cli, viaLocalProxy: needsProxy });
      }, isActive ? 'is-active' : '');
      item.append(make('span', `${isActive ? '✓ ' : ''}${cliName(cli)}`));
      if (needsProxy) item.append(make('small', t('airLocalCliBadgeProxy')));
      menu.append(item);
    }
    apply.append(summary, menu);
    return apply;
  }

  function renderBar(host, {
    data, localCli, agyState, cliName, displayName, onReset, onSync, onActivateAgy, onDeactivateAgy,
  }) {
    if (!host) return;
    const providers = (data?.providers || []).filter(p => !p.cliRelay);
    const slots = [];
    const buildCliSlot = (cli, allowedAppTypes) => {
      const entry = localCli && localCli[cli];
      const state = entry?.state || 'official';
      const mode = entry?.mode || (state === 'provider' ? 'direct' : 'official');
      const slot = make('div', null, `air-local-cli-slot${state === 'provider' ? (mode === 'local_proxy' ? ' is-proxy' : ' is-direct') : ''}`);
      slot.dataset.localCliSlot = cli;
      const head = make('div', null, 'air-local-cli-slot-head');
      const title = make('span', null, 'air-local-cli-slot-title');
      title.append(make('span', '', `air-local-cli-dot ${cli}`), make('span', cliName(cli)));
      const badgeClass = state === 'provider'
        ? (mode === 'local_proxy' ? 'proxy' : 'direct')
        : (state === 'unknown' ? 'custom' : '');
      const badgeText = state === 'provider'
        ? t(mode === 'local_proxy' ? 'airLocalCliBadgeProxy' : 'airLocalCliBadgeDirect')
        : (state === 'unknown' ? t('airLocalCliBadgeCustom') : t('airLocalCliBadgeNative'));
      head.append(title, make('span', badgeText, `air-local-cli-badge ${badgeClass}`));

      const select = document.createElement('select');
      select.setAttribute('aria-label', cliName(cli));
      const nativeOpt = make('option', t('airLocalCliNativeDefault'));
      nativeOpt.value = '__native__';
      select.append(nativeOpt);

      const candidates = providers.filter(p => {
        if (!allowedAppTypes.includes(p.appType)) return false;
        const isTerminalBuiltin = p.id === `${p.appType}-official` && !p.officialAccountId;
        return !isTerminalBuiltin;
      });
      const directList = candidates.filter(p => !providerRequiresLocalProxy(p));
      const proxyList = candidates.filter(p => providerRequiresLocalProxy(p));
      const addGroup = (labelKey, list, viaProxy) => {
        if (!list.length) return;
        const group = document.createElement('optgroup');
        group.label = t(labelKey);
        for (const p of list) {
          const suffix = allowedAppTypes.length > 1 ? ` · ${cliName(p.appType)}` : '';
          const opt = make('option', `${displayName(p)}${suffix}`);
          opt.value = `${p.appType}:${p.id}:${viaProxy ? 'proxy' : 'direct'}`;
          group.append(opt);
        }
        select.append(group);
      };
      addGroup('airLocalCliGroupDirect', directList, false);
      addGroup('airLocalCliGroupProxy', proxyList, true);

      let currentVal = '__native__';
      if (state === 'provider' && entry?.providerId) {
        const match = candidates.find(p => p.id === entry.providerId && (!entry.providerAppType || p.appType === entry.providerAppType));
        if (match) {
          const viaProxy = entry.mode === 'local_proxy' || providerRequiresLocalProxy(match);
          currentVal = `${match.appType}:${match.id}:${viaProxy ? 'proxy' : 'direct'}`;
        } else {
          const fallback = make('option', `${entry.providerId}`);
          fallback.value = '__matched_other__';
          select.append(fallback);
          currentVal = '__matched_other__';
        }
      } else if (state === 'unknown') {
        const unknownOpt = make('option', `${t('airLocalCliBadgeCustom')}${entry?.baseUrl ? ` (${entry.baseUrl})` : ''}`);
        unknownOpt.value = '__unknown__';
        unknownOpt.disabled = true;
        select.append(unknownOpt);
        currentVal = '__unknown__';
      }
      select.value = currentVal;
      select.onchange = async () => {
        const picked = select.value;
        if (picked === '__native__') {
          const ok = await onReset(cli, allowedAppTypes[0]);
          if (!ok) select.value = currentVal;
          return;
        }
        const [appType, ...rest] = picked.split(':');
        const modeTag = rest.pop();
        const providerId = rest.join(':');
        const provider = providers.find(p => p.appType === appType && p.id === providerId);
        if (!provider) { select.value = currentVal; return; }
        const ok = await onSync(provider, { targetCli: cli, viaLocalProxy: modeTag === 'proxy' });
        if (!ok) select.value = currentVal;
      };

      const hintKey = state === 'provider'
        ? (mode === 'local_proxy' ? 'airLocalCliHintProxy' : 'airLocalCliHintDirect')
        : (state === 'unknown' ? 'airLocalCliHintCustom' : 'airLocalCliHintNative');
      const hintLine = make('span', t(hintKey), 'air-local-cli-hint');
      const pathLine = make('span', localCliPath(localCli, cli), 'air-local-cli-path');
      pathLine.title = localCliPath(localCli, cli);
      slot.append(head, select, hintLine, pathLine);
      return slot;
    };

    slots.push(buildCliSlot('claude', ['claude']));
    slots.push(buildCliSlot('codex', ['codex']));
    if (agyState) {
      const activeId = agyState.active || '';
      const slot = make('div', null, `air-local-cli-slot${activeId ? ' is-direct' : ''}`);
      slot.dataset.localCliSlot = 'agy';
      const head = make('div', null, 'air-local-cli-slot-head');
      const title = make('span', null, 'air-local-cli-slot-title');
      title.append(make('span', '', 'air-local-cli-dot agy'), make('span', cliName('agy')));
      head.append(title, make('span', activeId ? t('airLocalCliBadgeDirect') : t('airLocalCliBadgeNative'), `air-local-cli-badge ${activeId ? 'direct' : ''}`));
      const select = document.createElement('select');
      select.setAttribute('aria-label', cliName('agy'));
      const localOpt = make('option', t('airOfficialAcctAgyLocal'));
      localOpt.value = '__local__';
      if (agyState.local && agyState.local.disabled) localOpt.disabled = true;
      select.append(localOpt);
      for (const acct of agyState.accounts || []) {
        const opt = make('option', acct.label || acct.email || acct.id.slice(0, 6));
        opt.value = acct.id;
        select.append(opt);
      }
      let currentVal = activeId || '__local__';
      select.value = currentVal;
      select.onchange = async () => {
        const picked = select.value;
        const ok = picked === '__local__'
          ? await onDeactivateAgy()
          : await onActivateAgy(picked);
        if (ok === false) select.value = currentVal;
        else currentVal = picked;
      };
      const agyHint = make('span', t(activeId ? 'airLocalCliHintDirect' : 'airLocalCliHintNative'), 'air-local-cli-hint');
      const agyPath = make('span', localCliPath(localCli, 'agy'), 'air-local-cli-path');
      agyPath.title = localCliPath(localCli, 'agy');
      slot.append(head, select, agyHint, agyPath);
      slots.push(slot);
    }
    slots.push(buildCliSlot('opencode', ['claude', 'codex']));
    slots.push(buildCliSlot('zcode', ['claude', 'codex']));
    slots.push(buildCliSlot('kimi', ['claude', 'codex']));
    host.replaceChildren(...slots);
  }

  async function resetLocalCli(cli, appType, { context, localCli, cliName, reload }) {
    const path = localCliPath(localCli, cli);
    if (!confirm(t('airLocalCliResetConfirm', { cli: cliName(cli), path }))) return false;
    try {
      await context.api(
        `/api/providers/${encodeURIComponent(appType)}/${encodeURIComponent(`${appType}-official`)}/sync-local`,
        { targetCli: cli, reset: true },
        'POST',
      );
      context.notice(t('airLocalCliResetDone', { cli: cliName(cli) }));
      await reload();
      return true;
    } catch (error) {
      context.notice(t('airProviderSyncToTerminalFailed', { message: error.message }));
      return false;
    }
  }

  async function syncToTerminal(provider, options, { context, localCli, cliName, displayName, reload }) {
    const targetCli = options?.targetCli || provider.appType;
    const viaLocalProxy = options?.viaLocalProxy === true || providerRequiresLocalProxy(provider);
    const path = localCliPath(localCli, targetCli);
    const terminal = provider.id === `${provider.appType}-official` && !provider.officialAccountId;
    const confirmMsg = viaLocalProxy
      ? t('airLocalCliProxyConfirm', { name: displayName(provider), cli: cliName(targetCli), path })
      : t('airProviderSyncToTerminalConfirm', { name: displayName(provider), cli: cliName(targetCli), path });
    if (!confirm(confirmMsg)) return false;
    try {
      const payload = { targetCli, ...(viaLocalProxy ? { viaLocalProxy: true } : {}), ...(terminal ? { reset: true } : {}) };
      const result = await context.api(
        `/api/providers/${encodeURIComponent(provider.appType)}/${encodeURIComponent(provider.id)}/sync-local`,
        payload,
        'POST',
      );
      const written = result && Array.isArray(result.files) && result.files.length ? result.files[0] : path;
      context.notice(t('airProviderSyncToTerminalDone', { path: written }));
      await reload();
      return true;
    } catch (error) {
      context.notice(t('airProviderSyncToTerminalFailed', { message: error.message }));
      return false;
    }
  }

  const SCENES = Object.freeze([
    ['accounts', 'airProviderSceneAccounts'],
    ['terminal', 'airProviderSceneTerminal'],
    ['usage', 'airProviderSceneUsage'],
  ]);

  function countSyncedTerminalClis(localCli, agyState) {
    let count = 0;
    if (localCli) {
      for (const cli of ['claude', 'codex', 'opencode', 'zcode', 'kimi']) {
        if (localCli[cli]?.state === 'provider') count += 1;
      }
    }
    if (agyState && agyState.active) count += 1;
    return count;
  }

  function updateTerminalSceneBadge(localCli, agyState) {
    const badge = document.getElementById('air-scene-terminal-count');
    if (!badge) return;
    const synced = countSyncedTerminalClis(localCli, agyState);
    badge.textContent = synced > 0
      ? t('airProviderSceneTerminalSynced', { count: synced })
      : t('airProviderSceneTerminalAdvanced');
    badge.classList.toggle('is-synced', synced > 0);
  }

  function renderSceneBar({ isExpertView, onSelectScene, onToggleViewMode }) {
    const bar = make('div', null, 'air-provider-scene-bar');
    const tabs = make('div', null, 'air-provider-scene-tabs');
    tabs.setAttribute('role', 'tablist');
    for (const [id, labelKey] of SCENES) {
      const tab = button('', () => onSelectScene(id), 'air-provider-scene-tab');
      tab.dataset.providerScene = id;
      tab.setAttribute('role', 'tab');
      tab.append(make('span', t(labelKey)));
      if (id === 'accounts') {
        const cnt = make('span', '0', 'air-provider-scene-badge');
        cnt.id = 'air-scene-accounts-count';
        tab.append(cnt);
      } else if (id === 'terminal') {
        const cnt = make('span', t('airProviderSceneTerminalAdvanced'), 'air-provider-scene-badge');
        cnt.id = 'air-scene-terminal-count';
        tab.append(cnt);
      }
      tabs.append(tab);
    }
    const expert = isExpertView();
    const viewToggle = button('', () => onToggleViewMode(), `air-view-toggle${expert ? ' is-expert' : ''}`);
    viewToggle.id = 'air-provider-view-toggle';
    viewToggle.setAttribute('role', 'switch');
    viewToggle.setAttribute('aria-checked', String(expert));
    viewToggle.title = t('airProviderViewToggleHint');
    const track = make('span', null, 'air-view-toggle-track');
    track.append(make('span', null, 'air-view-toggle-knob'));
    viewToggle.append(
      make('span', t(expert ? 'airProviderViewExpert' : 'airProviderViewSimple'), 'air-view-toggle-label'),
      track,
    );
    bar.append(tabs, viewToggle);
    return bar;
  }

  function syncSceneSelection(activeScene) {
    document.querySelectorAll('.air-provider-scene-tab').forEach(tab => {
      const active = tab.dataset.providerScene === activeScene;
      tab.classList.toggle('active', active);
      tab.setAttribute('aria-selected', String(active));
    });
    document.querySelectorAll('.air-provider-scene-panel').forEach(panel => {
      panel.hidden = panel.dataset.scenePanel !== activeScene;
    });
  }

  function syncViewModeDom(expert) {
    const page = document.querySelector('.air-provider-page');
    if (page) page.classList.toggle('is-expert-view', expert);
    const toggle = document.getElementById('air-provider-view-toggle');
    if (toggle) {
      toggle.classList.toggle('is-expert', expert);
      toggle.setAttribute('aria-checked', String(expert));
      const label = toggle.querySelector('.air-view-toggle-label');
      if (label) label.textContent = t(expert ? 'airProviderViewExpert' : 'airProviderViewSimple');
    }
    document.querySelectorAll('.air-provider-card-details').forEach(item => {
      item.open = expert;
    });
  }

  function renderSharePanel({ onImport, onOpenRecords }) {
    const sharePanel = make('section', null, 'admin-panel air-provider-share-panel');
    const shareHead = make('div', null, 'admin-panel-head');
    const shareCopy = make('div');
    shareCopy.append(make('h3', t('airProviderShareCardTitle')), make('p', t('airProviderShareCardDesc')));
    const shareActions = make('div', null, 'air-provider-share-actions');
    shareActions.append(
      button(t('airProviderImportShareCode'), onImport, 'air-provider-utility-btn'),
      button(t('airProviderShareCardOpen'), onOpenRecords, 'primary'),
    );
    shareHead.append(shareCopy, shareActions);
    sharePanel.append(shareHead);
    return sharePanel;
  }

  root.MultiCCAirProviderLocalCli = Object.freeze({
    SCENES,
    providerRequiresLocalProxy,
    compatibleLocalClisFor,
    activeLocalClisFor,
    localCliPath,
    countSyncedTerminalClis,
    updateTerminalSceneBadge,
    renderSceneBar,
    syncSceneSelection,
    syncViewModeDom,
    renderSharePanel,
    renderPanel,
    renderApplyControl,
    renderBar,
    resetLocalCli,
    syncToTerminal,
  });
})(typeof window !== 'undefined' ? window : null);
