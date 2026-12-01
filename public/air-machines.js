/* Web 端多电脑极窄轨道 Rail（方案 A）、移动端横向胶囊条、页头远程徽章与管理弹窗。
 *
 * 设计要点：
 *   - 单电脑模式（未配对远程电脑且非远程作用域）下完全隐藏 Rail（--rail-w: 0px），
 *     零视觉干扰、不改变既有侧栏与聊天层像素布局；
 *   - 已配对 ≥1 台远程电脑（或处于 ?machine=<id> 远程作用域）时，桌面端最左浮现
 *     58px 电脑轨道、移动端在顶栏下显示横向胶囊条，点击直接整壳切换（保留完整侧栏，
 *     不再在控制台里套 iframe）；⌘/Ctrl+点击或中键在新标签页打开并排查看；
 *   - 入口电脑接口（/api/machines、/api/machines/grants 等）由 machine-scope.js 放行直连，
 *     因此在远程电脑页里同样能实时看到所有电脑并一键切回或切到其他电脑。 */
(function (root) {
  'use strict';

  const snapshots = new Map();     // id → { directories, clis, tasks, stats, online, at }
  const warming = new Set();
  const FRESH_MS = 45000;
  let machines = [];               // [self, ...remotes]
  let selfMachine = null;
  let dialog = null;
  let ctxMenu = null;
  let tipEl = null;
  let stripEl = null;
  let loaded = false;
  let loadingPromise = null;
  let refreshTimer = null;

  const tr = (key, params) => {
    try {
      const out = typeof root.t === 'function' ? root.t(key, params) : '';
      if (out && out !== key) return out;
    } catch (_) {}
    return key;
  };
  const scope = () => root.MultiCCMachineScope || null;
  const currentId = () => scope()?.id || (selfMachine?.id || 'self');

  function node(tag, text, cls) {
    const el = document.createElement(tag);
    if (text != null) el.textContent = text;
    if (cls) el.className = cls;
    return el;
  }
  function btn(text, click, cls) {
    const b = node('button', text, cls);
    b.type = 'button';
    if (click) b.onclick = click;
    return b;
  }

  async function requestJson(url, body, method) {
    try { if (root.multiccAuthReady) await root.multiccAuthReady; } catch (_) {}
    const init = {
      method: method || (body !== undefined ? 'POST' : 'GET'),
      headers: { Accept: 'application/json' },
    };
    if (body !== undefined) {
      init.headers['Content-Type'] = 'application/json';
      init.body = JSON.stringify(body);
    }
    const res = await root.fetch(url, init);
    const text = await res.text();
    let data = {};
    try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { error: text }; }
    if (!res.ok) throw new Error(data?.error || data?.message || `HTTP ${res.status}`);
    return data;
  }

  function avatarLetters(name, isLocal) {
    const clean = String(name || '').trim();
    if (!clean) return isLocal ? 'PC' : 'R';
    const words = clean.split(/[\s._-]+/).filter(Boolean);
    if (/^[\x00-\x7f]+$/.test(clean)) {
      if (words.length >= 2) return words.slice(0, 3).map(w => w[0]).join('').toUpperCase();
      return clean.slice(0, 3).toUpperCase();
    }
    return clean.slice(0, 2);
  }

  function shortLabel(item) {
    if (item.local) return tr('airMachinesLocalShort');
    const clean = String(item.name || item.id || '').trim();
    return clean.length > 5 ? clean.slice(0, 5) : clean;
  }

  function taskStats(tasks) {
    let running = 0, waiting = 0, error = 0;
    const statusOf = root.MultiCCAirAdmin?.taskStatus;
    for (const task of (Array.isArray(tasks) ? tasks : [])) {
      if (!task || task.status === 'archived') continue;
      const st = String(statusOf ? statusOf(task) : (task.runState || task.status || '')).toLowerCase();
      if (st === 'running' || st === 'starting') running += 1;
      else if (st === 'error') error += 1;
      else if (st === 'waiting') waiting += 1;
    }
    return { running, waiting, error };
  }

  function machineUrl(item, opts = {}) {
    const query = new URLSearchParams();
    if (!item.local) {
      query.set('machine', item.id);
      if (item.name) query.set('machineName', item.name);
      if (item.origin) query.set('machineOrigin', item.origin);
    }
    if (opts.view) query.set('view', opts.view);
    if (opts.dir) query.set('dir', opts.dir);
    const qs = query.toString();
    return qs ? `/air?${qs}` : '/air';
  }

  function switchTo(item, opts = {}) {
    closeMenus();
    if (!item) return;
    const url = machineUrl(item, opts);
    if (opts.newTab) {
      const openFn = scope()?.openRaw || ((u, t, f) => root.open(u, t, f));
      openFn(url, '_blank', 'noopener');
      return;
    }
    const isSame = item.local ? !scope() : scope()?.id === item.id;
    if (isSame && !opts.view && !opts.dir) return;
    root.location.assign(url);
  }

  function closeMenus() {
    if (ctxMenu) { ctxMenu.remove(); ctxMenu = null; }
    if (tipEl) { tipEl.remove(); tipEl = null; }
  }

  function showTip(anchor, item) {
    if (tipEl) { tipEl.remove(); tipEl = null; }
    const snap = snapshots.get(item.id);
    const online = item.local ? true : snap?.online;
    const statusText = online === true ? tr('airMachinesOnline')
      : online === false ? tr('airMachinesOffline')
      : tr('airMachinesConnecting');
    const st = snap?.stats;
    const statsParts = [];
    if (st?.running) statsParts.push(`${st.running} ${tr('airStateRunning') || '运行中'}`);
    if (st?.waiting) statsParts.push(`${st.waiting} ${tr('airStateWaiting') || '等待回复'}`);
    if (st?.error) statsParts.push(`${st.error} ${tr('airStateError') || '出错'}`);
    const tip = node('div', null, 'machine-rail-tip');
    tip.append(
      node('strong', `${item.name}${item.local ? tr('airMachinesEntrySuffix') : ''}`),
      node('small', [statusText, ...statsParts].join(' · ')),
      node('small', tr('airMachinesRailTip')),
    );
    document.body.append(tip);
    const rect = anchor.getBoundingClientRect();
    tip.style.left = `${rect.right + 10}px`;
    tip.style.top = `${Math.max(8, Math.min(rect.top, root.innerHeight - tip.offsetHeight - 10))}px`;
    tipEl = tip;
  }

  function openContextMenu(event, item) {
    closeMenus();
    const menu = node('div', null, 'machine-ctx-menu');
    menu.setAttribute('role', 'menu');
    const snap = snapshots.get(item.id);
    const online = item.local ? true : snap?.online;
    const head = node('div', null, 'machine-ctx-head');
    head.append(
      node('span', item.name),
      node('span', online === false ? tr('airMachinesOffline') : tr('airMachinesOnline')),
    );
    menu.append(head);
    menu.append(btn(tr('airMachinesSwitchTo'), () => switchTo(item)));
    menu.append(btn(`${tr('airMachinesOpenNewTab')} ↗`, () => switchTo(item, { newTab: true })));
    menu.append(btn(tr('airMachinesSettings'), () => switchTo(item, { view: 'settings' })));
    if (!item.local) {
      menu.append(node('div', null, 'machine-ctx-sep'));
      menu.append(btn(tr('airMachinesReconnect'), () => { closeMenus(); openManager({ mode: 'connect', existing: item }); }));
      menu.append(btn(tr('airMachinesRemove'), () => { closeMenus(); void removeMachine(item); }, 'is-danger'));
    }
    document.body.append(menu);
    const x = Math.max(8, Math.min(event.clientX, root.innerWidth - menu.offsetWidth - 8));
    const y = Math.max(8, Math.min(event.clientY, root.innerHeight - menu.offsetHeight - 8));
    menu.style.left = `${x}px`;
    menu.style.top = `${y}px`;
    ctxMenu = menu;
  }

  function badgeInfo(item) {
    const st = snapshots.get(item.id)?.stats;
    if (!st) return null;
    if (st.error > 0) return { count: st.error, cls: 'is-error' };
    if (st.waiting > 0) return { count: st.waiting, cls: 'is-waiting' };
    if (st.running > 0) return { count: st.running, cls: '' };
    return null;
  }

  function updateScopeChip() {
    const chip = document.getElementById('machine-scope-chip');
    if (!chip) return;
    const sc = scope();
    if (!sc) {
      chip.hidden = true;
      return;
    }
    const current = machines.find(m => m.id === sc.id);
    const snap = snapshots.get(sc.id);
    const offline = snap?.online === false;
    const label = current?.name || sc.name || sc.id;
    chip.hidden = false;
    chip.className = `machine-scope-chip${offline ? ' is-offline' : ''}`;
    chip.title = tr('airMachinesShellTarget', { name: label });
    chip.replaceChildren(
      node('span', null, 'machine-scope-chip-dot'),
      node('span', offline ? `${label} · ${tr('airMachinesOffline')}` : label),
    );
    chip.onclick = () => openManager(offline && current ? { mode: 'connect', existing: current } : {});
  }

  function ensureMobileStrip() {
    if (stripEl && stripEl.isConnected) return stripEl;
    const main = document.querySelector('main');
    if (!main) return null;
    stripEl = document.getElementById('machine-mobile-strip') || node('nav', null, 'machine-mobile-strip');
    stripEl.id = 'machine-mobile-strip';
    stripEl.setAttribute('aria-label', tr('airMachines'));
    const header = document.getElementById('task-header');
    if (header && header.parentNode === main) main.insertBefore(stripEl, header);
    else main.prepend(stripEl);
    return stripEl;
  }

  function renderRail() {
    const rail = document.getElementById('machine-rail');
    const hasRail = machines.length > 1 || Boolean(scope());
    if (hasRail) document.documentElement.dataset.machineRail = 'on';
    else delete document.documentElement.dataset.machineRail;

    updateScopeChip();

    if (rail) {
      rail.hidden = !hasRail;
      if (hasRail) {
        rail.replaceChildren();
        const active = currentId();
        for (const item of machines) {
          const snap = snapshots.get(item.id);
          const online = item.local ? true : snap?.online;
          const isCurrent = item.local ? !scope() : active === item.id;
          const button = node('button', null, [
            'machine-rail-item',
            item.local ? 'is-local' : 'is-remote',
            online === false ? 'is-offline' : '',
          ].filter(Boolean).join(' '));
          button.type = 'button';
          button.dataset.machineId = item.id;
          button.setAttribute('aria-current', String(isCurrent));
          button.setAttribute('aria-label', `${item.name}${item.local ? tr('airMachinesEntrySuffix') : ''}`);

          const avatar = node('span', avatarLetters(item.name, item.local), 'machine-rail-avatar');
          const dot = node('span', null, `machine-rail-dot${online === true ? ' is-online' : online === false ? ' is-offline' : ''}`);
          avatar.append(dot);
          const badge = badgeInfo(item);
          if (badge) avatar.append(node('span', String(badge.count), `machine-rail-badge ${badge.cls}`.trim()));

          button.append(avatar, node('span', shortLabel(item), 'machine-rail-label'));
          button.onclick = event => switchTo(item, { newTab: event.metaKey || event.ctrlKey });
          button.onauxclick = event => { if (event.button === 1) switchTo(item, { newTab: true }); };
          button.oncontextmenu = event => { event.preventDefault(); openContextMenu(event, item); };
          button.onmouseenter = () => showTip(button, item);
          button.onmouseleave = () => { if (tipEl) { tipEl.remove(); tipEl = null; } };
          rail.append(button);
        }
        rail.append(node('div', null, 'machine-rail-spacer'));
        const addBtn = btn('＋', () => openManager(), 'machine-rail-add');
        addBtn.id = 'machine-rail-manage';
        addBtn.title = tr('airMachines');
        addBtn.setAttribute('aria-label', tr('airMachines'));
        rail.append(addBtn);
      }
    }

    const strip = ensureMobileStrip();
    if (strip) {
      strip.hidden = !hasRail;
      if (hasRail) {
        strip.replaceChildren();
        const active = currentId();
        for (const item of machines) {
          const snap = snapshots.get(item.id);
          const online = item.local ? true : snap?.online;
          const isCurrent = item.local ? !scope() : active === item.id;
          const pill = btn('', () => switchTo(item), `machine-strip-pill${item.local ? '' : ' is-remote'}`);
          pill.dataset.machineId = item.id;
          pill.setAttribute('aria-current', String(isCurrent));
          pill.append(
            node('span', null, `machine-strip-dot${online === true ? ' is-online' : ''}`),
            node('span', shortLabel(item)),
          );
          const badge = badgeInfo(item);
          if (badge) pill.append(node('span', String(badge.count), `machine-strip-badge ${badge.cls}`.trim()));
          strip.append(pill);
        }
        const managePill = btn('＋', () => openManager(), 'machine-strip-pill');
        managePill.setAttribute('aria-label', tr('airMachines'));
        strip.append(managePill);
      }
    }

    updateSettingsEntry();
  }

  async function warmSnapshots(force) {
    const sc = scope();
    for (const item of machines) {
      // 在远程作用域下，跳过对入口本机 /api/air 的请求以严格保持代理隔离不变式
      if (item.local && sc) {
        if (!snapshots.has(item.id)) snapshots.set(item.id, { directories: [], clis: [], tasks: [], stats: null, online: true, at: Date.now() });
        continue;
      }
      if (warming.has(item.id)) continue;
      const cached = snapshots.get(item.id);
      if (!force && cached && Date.now() - cached.at < FRESH_MS) continue;
      warming.add(item.id);
      const url = item.local ? '/api/air' : `/api/machines/${encodeURIComponent(item.id)}/proxy/api/air`;
      requestJson(url).then(snap => {
        const directories = snap.directories || [];
        const clis = snap.clis || [];
        const tasks = snap.tasks || [];
        snapshots.set(item.id, { directories, clis, tasks, stats: taskStats(tasks), online: true, at: Date.now() });
        renderRail();
      }).catch(() => {
        const prev = snapshots.get(item.id) || { directories: [], clis: [], tasks: [], stats: null };
        snapshots.set(item.id, { ...prev, online: false, at: Date.now() });
        renderRail();
      }).finally(() => {
        warming.delete(item.id);
      });
    }
  }

  async function load(force) {
    if (loadingPromise && !force) return loadingPromise;
    loadingPromise = (async () => {
      try {
        const data = await requestJson('/api/machines');
        selfMachine = data.self ? { ...data.self, local: true } : null;
        const remotes = Array.isArray(data.machines) ? data.machines.map(m => ({ ...m, local: false })) : [];
        machines = selfMachine ? [selfMachine, ...remotes] : remotes;
        if (scope() && !machines.some(m => m.id === scope().id)) {
          machines.push({ id: scope().id, name: scope().name || scope().id, origin: scope().origin || '', local: false });
        }
        if (force) snapshots.clear();
        loaded = true;
        renderRail();
        void warmSnapshots(force);
      } catch (_) {
        // 即使 /api/machines 暂不可用，若处于远程作用域仍显示页头身份徽章
        if (scope()) {
          machines = [{ id: scope().id, name: scope().name || scope().id, origin: scope().origin || '', local: false }];
          renderRail();
        }
      } finally {
        loadingPromise = null;
      }
    })();
    return loadingPromise;
  }

  async function removeMachine(item) {
    if (!root.confirm(`${tr('airMachinesRemoveConfirm')} ${item.name}`)) return false;
    try {
      const result = await requestJson(`/api/machines/${encodeURIComponent(item.id)}`, undefined, 'DELETE');
      snapshots.delete(item.id);
      if (scope()?.id === item.id) {
        root.location.assign('/air');
        return true;
      }
      await load(true);
      root.MultiCCAirQuickMachine?.refresh?.();
      if (!result.remoteRevoked) {
        const noticeEl = document.getElementById('notice');
        if (noticeEl) noticeEl.textContent = tr('airMachinesRemoveOffline');
      }
      return true;
    } catch (e) {
      root.alert?.(e.message || String(e));
      return false;
    }
  }

  function ensureDialog() {
    if (dialog && dialog.isConnected) return dialog;
    dialog = document.createElement('dialog');
    dialog.id = 'machine-manager-dialog';
    dialog.className = 'machine-dialog';
    const head = node('div', null, 'machine-dialog-head');
    const title = node('h2', tr('airMachines'));
    const closeBtn = btn('✕', () => dialog.close(), 'machine-dialog-close');
    closeBtn.setAttribute('aria-label', tr('close') || '关闭');
    head.append(title, closeBtn);
    const body = node('div', null, 'machine-dialog-body');
    dialog.append(head, body);
    dialog.addEventListener('click', event => { if (event.target === dialog) dialog.close(); });
    dialog._title = title;
    dialog._body = body;
    document.body.append(dialog);
    return dialog;
  }

  function renderManagerList(body) {
    body.replaceChildren();
    const toolbar = node('div', null, 'machine-toolbar');
    toolbar.append(
      btn(`＋ ${tr('airMachinesAdd')}`, () => renderManagerConnect(body), 'primary'),
      btn(tr('airMachinesGrants'), () => void renderManagerGrants(body)),
      btn(tr('refresh'), async () => { await load(true); renderManagerList(body); }),
    );
    body.append(toolbar);

    const list = node('div', null, 'machine-list');
    const active = currentId();
    for (const item of machines) {
      const snap = snapshots.get(item.id);
      const online = item.local ? true : snap?.online;
      const isCurrent = item.local ? !scope() : active === item.id;
      const row = node('div', null, `machine-row${isCurrent ? ' is-current' : ''}`);
      const info = node('div', null, 'machine-row-info');
      const avatar = node('span', avatarLetters(item.name, item.local), 'machine-rail-avatar');
      avatar.append(node('span', null, `machine-rail-dot${online === true ? ' is-online' : online === false ? ' is-offline' : ''}`));
      const copy = node('div', null, 'machine-row-copy');
      copy.append(
        node('strong', `${item.name}${item.local ? tr('airMachinesEntrySuffix') : ''}`),
        node('small', item.local
          ? tr('airMachinesOnline')
          : `${online === false ? tr('airMachinesOffline') : tr('airMachinesOnline')}${item.origin ? ` · ${item.origin}` : ''}`),
      );
      info.append(avatar, copy);

      const actions = node('div', null, 'machine-row-actions');
      if (!isCurrent) actions.append(btn(tr('airMachinesSwitchTo'), () => { dialog.close(); switchTo(item); }, 'primary'));
      actions.append(btn(`${tr('airMachinesOpenNewTab')} ↗`, () => { dialog.close(); switchTo(item, { newTab: true }); }));
      actions.append(btn(tr('airMachinesSettings'), () => { dialog.close(); switchTo(item, { view: 'settings' }); }));
      if (!item.local) {
        actions.append(btn(tr('airMachinesReconnect'), () => renderManagerConnect(body, item)));
        actions.append(btn(tr('airMachinesRemove'), async () => {
          if (await removeMachine(item) && dialog?.open) renderManagerList(body);
        }));
      }
      row.append(info, actions);
      list.append(row);
    }
    body.append(list);
  }

  function renderManagerConnect(body, existing) {
    dialog._title.textContent = tr(existing ? 'airMachinesReconnectTitle' : 'airMachinesAdd');
    body.replaceChildren();
    const form = node('form', null, 'machine-form');
    const inputs = {};
    const fields = [
      ['name', tr('airMachinesName'), 'text', existing?.name || ''],
      ['origin', tr('airMachinesOrigin'), 'url', existing?.origin || ''],
      ['password', tr('airMachinesPassword'), 'password', ''],
    ];
    for (const [key, label, type, value] of fields) {
      const row = node('label', label);
      const input = document.createElement('input');
      input.type = type;
      input.required = true;
      input.value = value;
      input.autocomplete = key === 'password' ? 'off' : 'on';
      inputs[key] = input;
      row.append(input);
      form.append(row);
    }
    form.append(
      node('p', tr('airMachinesPairHint'), 'machine-note'),
      node('p', tr('airMachinesInsecureHint'), 'machine-note'),
    );
    const errorEl = node('p', '', 'machine-warning');
    errorEl.hidden = true;
    const actions = node('div', null, 'machine-form-actions');
    const save = btn(tr('airMachinesVerify'), null, 'primary');
    save.type = 'submit';
    actions.append(
      btn(tr('cancel'), () => { dialog._title.textContent = tr('airMachines'); renderManagerList(body); }),
      save,
    );
    form.append(errorEl, actions);
    form.onsubmit = async event => {
      event.preventDefault();
      save.disabled = true;
      errorEl.hidden = true;
      const payload = {
        name: inputs.name.value,
        origin: inputs.origin.value,
        password: inputs.password.value,
        ...(existing ? { expectedId: existing.id } : {}),
      };
      inputs.password.value = '';
      try {
        const result = await requestJson('/api/machines', payload, 'POST');
        if (result?.id) snapshots.delete(result.id);
        await load(true);
        root.MultiCCAirQuickMachine?.refresh?.();
        dialog._title.textContent = tr('airMachines');
        renderManagerList(body);
      } catch (e) {
        errorEl.hidden = false;
        errorEl.textContent = e.message || String(e);
      } finally {
        payload.password = '';
        save.disabled = false;
      }
    };
    body.append(form);
  }

  async function renderManagerGrants(body) {
    dialog._title.textContent = tr('airMachinesEntryGrants');
    body.replaceChildren(node('p', tr('airMachinesLoading'), 'machine-note'));
    try {
      const data = await requestJson('/api/machines/grants');
      body.replaceChildren();
      const list = node('div', null, 'machine-grants-list');
      for (const grant of (data.grants || [])) {
        const row = node('div', null, 'machine-grant-row');
        row.append(
          node('span', grant.name),
          btn(tr('airMachinesRevoke'), async () => {
            if (!root.confirm(`${tr('airMachinesRevokeConfirm')} ${grant.name}`)) return;
            try {
              await requestJson(`/api/machines/grants/${encodeURIComponent(grant.id)}`, undefined, 'DELETE');
              void renderManagerGrants(body);
            } catch (e) {
              body.prepend(node('p', e.message || String(e), 'machine-warning'));
            }
          }),
        );
        list.append(row);
      }
      if (!list.children.length) body.append(node('p', tr('airMachinesNoGrants'), 'machine-note'));
      else body.append(list);
      body.append(btn(tr('airMachinesBack'), () => { dialog._title.textContent = tr('airMachines'); renderManagerList(body); }));
    } catch (e) {
      body.replaceChildren(
        node('p', e.message || String(e), 'machine-warning'),
        btn(tr('airMachinesBack'), () => { dialog._title.textContent = tr('airMachines'); renderManagerList(body); }),
      );
    }
  }

  function openManager(opts = {}) {
    const dlg = ensureDialog();
    dlg._title.textContent = tr('airMachines');
    if (opts.mode === 'connect') renderManagerConnect(dlg._body, opts.existing);
    else if (opts.mode === 'grants') void renderManagerGrants(dlg._body);
    else renderManagerList(dlg._body);
    if (!dlg.open) dlg.showModal();
    if (!loaded) void load().then(() => { if (dlg.open && !opts.mode) renderManagerList(dlg._body); });
  }

  function updateSettingsEntry() {
    const card = document.getElementById('air-settings-machines-card');
    if (!card) return;
    const remoteCount = machines.filter(m => !m.local).length;
    const sub = card.querySelector('small');
    if (sub) {
      sub.textContent = remoteCount > 0
        ? `${tr('airMachines')} · ${remoteCount}`
        : tr('airMachinesAdd');
    }
  }

  function mountSettings(section) {
    if (!section || section.querySelector('#air-settings-machines-card')) {
      updateSettingsEntry();
      return;
    }
    const grid = section.querySelector('.air-settings-grid');
    const card = btn('', () => openManager(), 'air-setting-card');
    card.id = 'air-settings-machines-card';
    card.dataset.airCard = 'machines';
    const copy = node('span', null, 'air-setting-copy');
    const remoteCount = machines.filter(m => !m.local).length;
    copy.append(
      node('strong', tr('airMachines')),
      node('small', remoteCount > 0 ? `${tr('airMachines')} · ${remoteCount}` : tr('airMachinesAdd')),
    );
    card.append(node('span', '🖥', 'air-setting-icon'), copy, node('span', '›'));
    if (grid) grid.append(card);
    else {
      const wrap = node('div', null, 'machine-settings-wrap');
      wrap.append(card);
      section.append(wrap);
    }
  }

  function boot() {
    if (!document.getElementById('machine-rail')) return;
    updateScopeChip();
    void load();
    refreshTimer = root.setInterval(() => {
      if (document.visibilityState === 'visible' && (machines.length > 1 || scope())) void warmSnapshots(false);
    }, FRESH_MS);
  }

  document.addEventListener('click', event => {
    if (ctxMenu && !ctxMenu.contains(event.target)) closeMenus();
  });
  document.addEventListener('keydown', event => {
    if (event.key === 'Escape') closeMenus();
  });
  root.addEventListener('multicc-machine-scope-ready', event => {
    const detail = event?.detail;
    if (detail?.id) {
      const prev = snapshots.get(detail.id) || { directories: [], clis: [], tasks: [], stats: null };
      snapshots.set(detail.id, { ...prev, online: detail.online !== false, at: Date.now() });
      const found = machines.find(m => m.id === detail.id);
      if (found && detail.name && !found.name) found.name = detail.name;
    }
    renderRail();
  });
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot);
  else boot();

  root.MultiCCAirMachines = {
    refresh: force => load(force),
    openManager,
    mountSettings,
    snapshot: id => snapshots.get(id) || null,
    remember: (id, directories, clis) => {
      const prev = snapshots.get(id) || {};
      snapshots.set(id, { ...prev, directories, clis: clis || [], online: true, at: Date.now() });
    },
    __stopForTest: () => { if (refreshTimer) { root.clearInterval(refreshTimer); refreshTimer = null; } },
  };
})(window);
