'use strict';

// Dialog-local request ownership and stable controls. Rendering never starts a
// request; empty/error results settle, and invalidated requests cannot publish.
(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.MultiCCRunConfigControls = api;
})(typeof window !== 'undefined' ? window : null, function () {
  function createCatalogLoader({ request, normalize, onLoaded }) {
    const catalogs = new Map(), errors = new Map(), pending = new Map();
    let generation = 0, closed = false;
    function invalidate() { ++generation; catalogs.clear(); errors.clear(); pending.clear(); }
    function load(cli) {
      if (closed) return Promise.reject(new Error('catalog_closed'));
      if (catalogs.has(cli)) return Promise.resolve(catalogs.get(cli));
      if (errors.has(cli)) return Promise.reject(errors.get(cli));
      if (pending.has(cli)) return pending.get(cli);
      const started = generation;
      const promise = Promise.resolve().then(() => {
        if (closed) throw new Error('catalog_closed');
        return started === generation ? request(cli) : load(cli);
      }).then(raw => {
        if (closed) throw new Error('catalog_closed');
        if (started !== generation) return load(cli);
        const catalog = normalize(raw);
        catalogs.set(cli, catalog);
        onLoaded(catalog);
        return catalog;
      }).catch(error => {
        if (!closed && started !== generation) return load(cli);
        if (!closed) errors.set(cli, error);
        throw error;
      }).finally(() => { if (pending.get(cli) === promise) pending.delete(cli); });
      pending.set(cli, promise);
      return promise;
    }
    return { catalogs, errors, load, invalidate, close() { closed = true; invalidate(); } };
  }

  function text(node, value) { if (node.textContent !== value) node.textContent = value; }
  function setValue(node, value) { if (node.value !== value) node.value = value; }
  function syncChildren(host, nodes) {
    const keep = new Set(nodes);
    for (const child of [...host.children]) if (!keep.has(child)) child.remove();
    nodes.forEach((node, index) => {
      const before = host.children[index] || null;
      if (before === node) return;
      if (host.moveBefore && node.parentNode === host) host.moveBefore(node, before);
      else host.insertBefore(node, before);
    });
  }

  // Reuse option/group nodes, including when a genuine catalog change adds or
  // removes models. Unchanged polling responses perform no child mutations.
  function syncOptions(select, entries) {
    const oldOptions = new Map([...select.options].map(node => [node.value, node]));
    const oldGroups = new Map([...select.children].filter(node => node.tagName === 'OPTGROUP')
      .map(node => [node.label, node]));
    const children = [], groups = new Map();
    for (const entry of entries) {
      const node = oldOptions.get(entry.value) || select.ownerDocument.createElement('option');
      // An explicit empty value differs from an absent value attribute: without
      // it, changing the label also changes the option's submitted value.
      if (node.getAttribute('value') !== entry.value) node.value = entry.value;
      text(node, entry.label);
      if (node.disabled !== !!entry.disabled) node.disabled = !!entry.disabled;
      if (!entry.group) { children.push(node); continue; }
      if (!groups.has(entry.group)) {
        const group = oldGroups.get(entry.group) || select.ownerDocument.createElement('optgroup');
        if (group.label !== entry.group) group.label = entry.group;
        groups.set(entry.group, { node: group, children: [] });
        children.push(group);
      }
      groups.get(entry.group).children.push(node);
    }
    for (const group of groups.values()) syncChildren(group.node, group.children);
    syncChildren(select, children);
  }

  const effortLabels = Object.freeze({
    '': '默认', default: '默认', minimal: '最低', low: '低', medium: '中',
    high: '高', xhigh: '超高', max: '最高', ultra: 'Ultra', none: '无', off: '关闭',
  });

  function effortChoiceLabel(choice) {
    return Object.hasOwn(effortLabels, choice.value) ? effortLabels[choice.value] : choice.label;
  }

  function toggle(doc, className, title, checked) {
    const label = doc.createElement('label');
    label.className = 'rc-check';
    const input = doc.createElement('input');
    input.type = 'checkbox';
    input.className = className;
    input.checked = checked;
    label.append(input, doc.createTextNode(title));
    return { label, input };
  }

  // 会话里存的是线路池本身；胶囊上的预设名靠两件事找回：保存时记下的
  // presetId，和给老数据兜底的池子指纹。指纹只比真正决定路由的三件事 ——
  // 线路、模型、是否自动挑模型 —— 加上优先级顺序；cli 只在两边都写了时才比：
  // 老版 Auto Provider 编辑器存预设时会把 cli 丢掉（rememberPreset 只留
  // providerId/model/priority），拿空串和真实车道全等会让旧预设永远匹配不上。
  function poolRows(list, clean) {
    return (Array.isArray(list) ? list : [])
      .filter(item => item && item.enabled !== false)
      .slice()
      .sort((a, b) => (Number(a.priority) || 0) - (Number(b.priority) || 0))
      .map(item => ({
        providerId: clean(item.providerId), model: clean(item.model), ...reasoningValues(item),
        autoModel: item.autoModel === true, cli: clean(item.cli),
      }));
  }

  function reasoningValues(record) {
    const legacy = record.effort === 'ultracode';
    return { effort: legacy ? 'xhigh' : String(record.effort || '').trim(), claudeWorkflow: record.claudeWorkflow === true || legacy };
  }

  function sameRow(row, other) {
    return !!row && !!other && row.providerId === other.providerId && row.model === other.model
      && row.effort === other.effort && row.claudeWorkflow === other.claudeWorkflow && row.autoModel === other.autoModel && (!row.cli || !other.cli || row.cli === other.cli);
  }

  function samePool(left, right) {
    return left.length === right.length && left.every((row, index) => sameRow(row, right[index]));
  }

  // 池子是预设的子集：从预设里删掉一条（或那条当时跑不了）之后，剩下的线路
  // 仍按原优先级顺序出现在预设里。
  function poolIsSubset(pool, preset) {
    let index = 0;
    for (const row of pool) {
      while (index < preset.length && !sameRow(row, preset[index])) index += 1;
      if (index >= preset.length) return false;
      index += 1;
    }
    return pool.length > 0;
  }

  function reasoningPreferences(doc, config, tt) {
    const legacy = config.effort === 'ultracode';
    const workflow = toggle(doc, 'rc-workflow', tt('claudeDynamicWorkflow', 'Claude 动态工作流'), config.claudeWorkflow === true || legacy);
    const subtasks = toggle(doc, 'rc-prefer-subtasks', tt('preferSubtasks', '多用子任务'), config.preferSubtasks === true);
    // 大白话说明：这个开关只往会话提示词里加一句话，提醒 AI 把能同时做的部分
    // 拆给子任务并行跑。不解释的话用户不知道「多用子任务」到底开了会发生什么。
    const subtasksHint = doc.createElement('p');
    subtasksHint.className = 'rc-fine rc-subtasks-hint';
    subtasksHint.textContent = tt('preferSubtasksHint',
      '开了之后：AI 干活时会把能同时做的部分拆成几个子任务一起跑（走下面的「子 agent」线路），主会话汇总结果，更快也更省额度。不开就全部由主会话一步一步做。');
    return { workflow, subtasks, subtasksHint, fields(allowWorkflow) {
      const enabled = allowWorkflow && workflow.input.checked;
      return {
        ...(enabled || config.claudeWorkflow || legacy ? { claudeWorkflow: enabled } : {}),
        ...(subtasks.input.checked || config.preferSubtasks ? { preferSubtasks: subtasks.input.checked } : {}),
      };
    } };
  }

  function renderEffortPicker(host, segButton, options, selected, fallback, onSelect) {
    host.replaceChildren();
    if (!options.length) return null;
    const values = options.map(choice => choice.value);
    if (!values.includes(selected)) selected = values.includes(fallback) ? fallback : values[0];
    for (const choice of options) {
      const button = segButton(host.ownerDocument, host, `rc-effort-${choice.value}`, effortChoiceLabel(choice), choice.desc);
      button.dataset.value = choice.value;
      button.onclick = () => onSelect(choice.value);
      button.setAttribute('aria-checked', String(choice.value === selected));
      button.classList.toggle('on', choice.value === selected);
    }
    return selected;
  }

  function createModelPicker({ select, custom, search, ai, customLabel }) {
    let binding = null, entries = [], customEdited = false;
    select.addEventListener('change', () => { customEdited = select.value === '__custom__'; });
    custom.addEventListener('input', () => { customEdited = true; });
    function paint(keep) {
      const needle = search.value.trim().toLowerCase();
      syncOptions(select, entries.filter(item => !needle || !item.value
        || item.value === '__custom__' || item.value === keep
        || `${item.label} ${item.value}`.toLowerCase().includes(needle)));
    }
    search.oninput = () => { const keep = select.value; paint(keep); setValue(select, keep); };
    return {
      update(value, cli, preferred, state) {
        const key = JSON.stringify([cli, value]);
        const same = key === binding;
        const editing = same && (customEdited || custom.ownerDocument.activeElement === custom)
          && select.value === '__custom__' && custom.value.trim() === preferred;
        binding = key;
        if (!same) { setValue(search, ''); customEdited = false; }
        let choices = ai.buildModelChoices(value, state);
        choices = [...new Set(Array.isArray(choices) && choices.length ? choices : ['', '__custom__'])];
        entries = choices.map(choice => ({ value: choice,
          label: choice === '__custom__' ? customLabel() : ai.modelChoiceLabel(choice, value, state),
          group: ai.modelChoiceGroup ? ai.modelChoiceGroup(choice, state) : '',
        }));
        search.hidden = !search.value && choices.filter(choice => choice && choice !== '__custom__').length <= 12;
        let wanted = ai.normalizeModel(value, preferred || '', state);
        if (!wanted) wanted = ai.defaultModelChoice(value, state) || '';
        const known = choices.includes(wanted);
        const chosen = editing ? '__custom__' : known ? wanted
          : wanted && choices.includes('__custom__') ? '__custom__' : choices[0];
        paint(chosen);
        setValue(select, chosen);
        if (!editing) setValue(custom, known ? '' : wanted);
        custom.hidden = select.value !== '__custom__';
      },
    };
  }

  // A row's draft object is its identity, so duplicate providers and reordering
  // stay distinct. Event handlers read the latest projection, never an old index.
  function createPoolList({ host, el, mark, tt, onCli, onModel, onCustom, onEffort, onWorkflow, onTier, onRemove, onMove }) {
    const doc = host.ownerDocument, views = new Map();
    let dragged = null;
    function create() {
      const node = el(doc, 'div', 'rc-row'), rank = el(doc, 'span', 'rc-rank');
      node.draggable = true;
      const main = el(doc, 'div', 'rc-row-main'), first = el(doc, 'div', 'rc-row-l1');
      const chip = el(doc, 'span', 'rc-cli-chip'), cli = el(doc, 'select', 'rc-chip rc-row-cli');
      cli.setAttribute('aria-label', tt('runConfigRowCli', '用哪个 CLI 跑这条线路'));
      const cliStatic = el(doc, 'span', 'rc-cli-static');
      cliStatic.hidden = true;
      chip.append(cli, cliStatic);
      const name = el(doc, 'b', 'rc-line-name');
      first.append(chip, name);
      const second = el(doc, 'div', 'rc-row-l2'), issue = el(doc, 'span', 'rc-issue');
      const aiNote = el(doc, 'span', 'rc-ai-auto-tag', tt('runConfigSmartAutoTag', '模型与推理强度由 AI 自动决定'));
      const model = el(doc, 'select', 'rc-select rc-row-model'), custom = el(doc, 'input', 'rc-row-model-custom');
      model.setAttribute('aria-label', tt('runConfigRowModel', '模型'));
      custom.maxLength = 100;
      const effort = el(doc, 'select', 'rc-select rc-row-effort');
      effort.setAttribute('aria-label', tt('runConfigEffortLabel', '推理强度'));
      const workflow = toggle(doc, 'rc-row-workflow', tt('claudeDynamicWorkflow', 'Claude 动态工作流'), false);
      const tier = el(doc, 'select', 'rc-select rc-row-tier');
      tier.setAttribute('aria-label', tt('runConfigRowTier', '档位'));
      const ops = el(doc, 'span', 'rc-ops'), handle = el(doc, 'button', 'rc-handle', '⠿');
      handle.type = 'button'; handle.title = tt('runConfigRowDrag', '拖动排序');
      const remove = el(doc, 'button', 'rc-remove', '✕');
      remove.type = 'button'; remove.title = tt('runConfigRowRemove', '移除这条线路');
      ops.append(handle, remove); main.append(first, second); node.append(rank, main, ops);
      const view = { node, rank, chip, cli, cliStatic, name, first, second, issue, aiNote, model, custom, effort, workflow, tier, handle, item: null, badge: null, icon: null };
      cli.onchange = () => onCli(view.item.key, cli.value);
      model.onchange = () => { view.customEdited = model.value === '__custom__'; if (view.customEdited) custom.value = ''; custom.hidden = !view.customEdited; onModel(view.item.key, model.value); };
      custom.oninput = () => { view.customEdited = true; onCustom(view.item.key, custom.value); };
      workflow.input.onchange = () => onWorkflow(view.item.key, workflow.input.checked);
      effort.onchange = () => onEffort(view.item.key, effort.value);
      tier.onchange = () => onTier(view.item.key, tier.value);
      remove.onclick = () => onRemove(view.item.key);
      node.ondragstart = event => { dragged = view.item.key; if (event.dataTransfer) event.dataTransfer.effectAllowed = 'move'; };
      node.ondragover = event => { event.preventDefault(); node.classList.add('rc-drop'); };
      node.ondragleave = () => node.classList.remove('rc-drop');
      node.ondragend = () => { dragged = null; node.classList.remove('rc-drop'); };
      node.ondrop = event => {
        event.preventDefault(); node.classList.remove('rc-drop');
        if (dragged) onMove(dragged, view.item.key);
        dragged = null;
      };
      return view;
    }
    return {
      update(items) {
        const keys = new Set(items.map(item => item.key));
        for (const [key, view] of views) if (!keys.has(key)) { view.node.remove(); views.delete(key); }
        const nodes = items.map((item, index) => {
          const view = views.get(item.key) || create();
          views.set(item.key, view);
          const same = view.item && view.item.cli === item.cli;
          const editing = same && (view.customEdited || doc.activeElement === view.custom)
            && view.model.value === '__custom__' && view.custom.value.trim() === item.wanted;
          if (!same) view.customEdited = false;
          view.item = item;
          view.node.dataset.providerId = item.id; view.node.dataset.cli = item.cli;
          const minimal = item.smartMinimal === true;
          view.node.classList.toggle('is-smart-minimal', minimal);
          view.node.draggable = !minimal;
          view.handle.hidden = minimal;
          text(view.rank, minimal ? '·' : String(index + 1)); text(view.name, item.name);
          if (!same) { view.icon?.remove(); view.icon = mark(doc, item.cli, 's'); view.chip.insertBefore(view.icon, view.cli); }
          view.cli.hidden = minimal;
          view.cliStatic.hidden = !minimal;
          if (minimal) {
            text(view.cliStatic, item.cliTitle);
          } else {
            syncOptions(view.cli, item.clis); setValue(view.cli, item.cli);
            if (view.cli.title !== item.cliTitle) view.cli.title = item.cliTitle;
          }
          if (item.badge) {
            if (!view.badge) { view.badge = item.badge; view.first.append(view.badge); }
            else { text(view.badge, item.badge.textContent); view.badge.title = item.badge.title; view.badge.style.cssText = item.badge.style.cssText; }
          } else { view.badge?.remove(); view.badge = null; }
          view.node.classList.toggle('rc-warn', !!item.issue);
          if (item.issue) {
            text(view.issue, `⚠ ${item.issue}`); syncChildren(view.second, [view.issue]);
          } else if (minimal) {
            syncChildren(view.second, [view.aiNote]);
          } else {
            syncOptions(view.model, item.models);
            const known = item.models.some(choice => choice.value === item.wanted);
            const chosen = editing ? '__custom__' : known ? item.wanted : item.wanted ? '__custom__' : item.models[0].value;
            setValue(view.model, chosen);
            if (!editing) setValue(view.custom, known ? '' : item.wanted);
            view.custom.hidden = chosen !== '__custom__';
            view.workflow.input.checked = item.workflowEnabled;
            syncOptions(view.effort, item.efforts); setValue(view.effort, item.effort);
            syncOptions(view.tier, item.tiers); setValue(view.tier, item.tier);
            syncChildren(view.second, [view.model, view.custom, ...(item.efforts.length ? [view.effort] : []), ...(item.showWorkflow ? [view.workflow.label] : []), ...(item.tiers.length ? [view.tier] : [])]);
          }
          return view.node;
        });
        const scroll = host.scrollTop;
        syncChildren(host, nodes);
        host.scrollTop = scroll;
      },
    };
  }

  function createSubagentSummaries({ tt, clean, subagentFamilyLabel }) {
    // 同步预览（dry run）→ 状态行文案。preview 的形状：
    //   { state:'loading' }
    //   { state:'ready', family, counts:{applied,deferred,unchanged,skipped,kept} }
    //   { state:'error', error }
    //   { state:'unavailable' }   ← 503：服务端加载的原生模块还是旧的，没有同步接口
    // 只产出 {tone, text}，不碰 DOM —— tests/test-run-config.js 直接调。
    function syncSummary(preview) {
      if (!preview || typeof preview !== 'object') return { tone: 'idle', text: '' };
      if (preview.state === 'loading') {
        return { tone: 'loading', text: tt('runConfigSyncChecking', '正在检查要更新的任务…') };
      }
      if (preview.state === 'error') {
        return { tone: 'error', text: tt('runConfigSyncPreviewFailed', '无法读取同步预览：{error}', { error: clean(preview.error) }) };
      }
      if (preview.state === 'unavailable') {
        return { tone: 'error', text: tt('runConfigSyncUnavailable', '服务端加载的原生模块是旧版本，暂不支持同步。重启一次 MultiCC 会自动按当前代码重新编译加载，之后改这个设置不需要再重启。') };
      }
      const counts = preview.counts && typeof preview.counts === 'object' ? preview.counts : {};
      const applied = Number(counts.applied) || 0;
      const deferred = Number(counts.deferred) || 0;
      const skipped = Number(counts.skipped) || 0;
      const kept = Number(counts.kept) || 0;
      const total = applied + deferred;
      // 单独设置过子 agent 的任务同步不碰：单独说一句，免得以为漏了。
      const suffix = (kept > 0 ? tt('runConfigSyncKeptSuffix', '，{k} 个单独设置过的保持不变', { k: kept }) : '')
        + (skipped > 0 ? tt('runConfigSyncSkippedSuffix', '，{k} 个跳过', { k: skipped }) : '');
      if (total > 0) {
        return {
          tone: 'ready',
          text: (total === 1
            ? tt('runConfigSyncPreviewOne', '将更新 1 个任务')
            : tt('runConfigSyncPreview', '将更新 {n} 个任务', { n: total })) + suffix,
        };
      }
      return {
        tone: 'ready',
        text: tt('runConfigSyncNothing', '没有需要更新的 {cli} 任务',
          { cli: subagentFamilyLabel(preview.family) || '' }) + suffix,
      };
    }

    // 清除全局默认前的确认文案（清除的 dry run 计数）：恢复随主的是跟随全局的任务。
    function clearSummary(preview) {
      const counts = preview && preview.counts && typeof preview.counts === 'object' ? preview.counts : {};
      return tt('runConfigClearPreview', '清除后 {n} 个跟随全局的 {cli} 任务恢复随主，新建任务也不再默认使用；单独设置过的 {k} 个不受影响。', {
        n: (Number(counts.applied) || 0) + (Number(counts.deferred) || 0), k: Number(counts.kept) || 0,
        cli: subagentFamilyLabel(preview && preview.family) || '' });
    }

    return { syncSummary, clearSummary };
  }

  // ── 会话账户行（Command Code / OpenCode API Key 账户 + Antigravity / WorkBuddy 隔离账号）──
  const ACCOUNT_CLIS = Object.freeze(['commandcode', 'opencode', 'agy', 'codebuddy']);
  const OPENCODE_ACCOUNT_LINES = Object.freeze(['opencode', 'opencode-go', 'opencodego']);
  const ACCOUNT_ADD_VALUE = '__add_account__';
  const AGY_ID_RE = /^[a-f0-9]{16}$/;

  function createAccountSection({
    doc, el, option, show, tt, scope, request, isRemote = false, entry, config, fixedStatus,
    getCli, getProvider, isNativeLine, nativeLineId, providerless, cliLabel, onChanged, onModelCatalog, isAlive,
  }) {
    let accountPicks = { ...(config.cliAccounts || {}) };
    let accountPicksReady = !entry.sessionId || config.cliAccounts !== undefined;
    const accountTouched = new Set();
    const accountLists = new Map(); // cli → 账户数组 | null（加载中）| Error
    let accountVanished = '';
    let commandcodeLogin;
    let commandcodeLoginLoading = false;
    let commandcodeLoginNotice = '';
    let catalogAccount = '';
    let pinnedCatalog = null;
    let catalogRequest = 0;
    let loadingCatalog = false;
    async function loadPinnedCatalog(force = false) {
      const id = lane() === 'agy' ? accountPicks.agy || '' : '';
      if (!force && id === catalogAccount) return pinnedCatalog?.models || [];
      const marker = ++catalogRequest;
      catalogAccount = id;
      pinnedCatalog = id ? { models: [] } : null;
      loadingCatalog = !!id;
      if (id) {
        try {
          const data = await request('/api/agy/models?accountId=' + encodeURIComponent(id) +
            (force ? '&refresh=1' : ''), undefined, 'GET');
          if (marker !== catalogRequest) return [];
          if (Array.isArray(data?.models)) {
            pinnedCatalog = data;
            scope()?.MultiCCProviderCatalog?.readAgyEfforts(data.efforts?.agy, id);
          }
        } catch (_) { /* The picker falls back to the offline options. */ }
      }
      if (marker === catalogRequest) {
        loadingCatalog = false;
        if (!isAlive || isAlive()) onModelCatalog?.();
      }
      return pinnedCatalog?.models || [];
    }
    let agyMeta = null; // { active, local }
    let agyLoading = false;
    let codebuddyMeta = null; // { active, local }
    let codebuddyLoading = false;
    let codebuddyLoginNotice = '';

    const field = el(doc, 'div', 'rc-field rc-account-field');
    field.append(el(doc, 'span', null, tt('runConfigAccountLabel', '账户')));
    const row = el(doc, 'div', 'rc-account-row');
    const select = el(doc, 'select', 'rc-account');
    select.setAttribute('aria-label', tt('runConfigAccountLabel', '账户'));
    const remove = el(doc, 'button', 'rc-account-delete', tt('runConfigAccountDelete', '删除'));
    remove.type = 'button';
    row.append(select, remove);

    const loginRow = el(doc, 'div', 'rc-account-login-row');
    const loginStatus = el(doc, 'span', 'rc-login-status');
    loginStatus.setAttribute('role', 'status');
    const loginBtn = el(doc, 'button', 'rc-account-login', tt('runConfigAccountLogin', '登录官方账号'));
    const loginRefresh = el(doc, 'button', 'rc-account-login-refresh', tt('runConfigAccountRefresh', '刷新登录状态'));
    loginBtn.type = loginRefresh.type = 'button';
    const loginLink = el(doc, 'a', 'rc-account-login-link', tt('runConfigAccountLoginOpen', '打开登录终端'));
    loginLink.target = '_blank';
    loginLink.rel = 'noopener';
    show(loginLink, false);
    loginRow.append(loginStatus, loginBtn, loginRefresh, loginLink);
    show(loginRow, false);

    // 内联添加表单：API Key 车道收名称+密钥；agy 车道只收名称，支持新建并登录或导入本机账号。
    const form = el(doc, 'div', 'rc-account-form');
    const nameInput = el(doc, 'input', 'rc-account-name');
    nameInput.type = 'text';
    nameInput.maxLength = 64;
    nameInput.placeholder = tt('runConfigAccountName', '名称（可选）');
    nameInput.setAttribute('aria-label', tt('runConfigAccountName', '名称（可选）'));
    const keyInput = el(doc, 'input', 'rc-account-key');
    keyInput.type = 'password';
    keyInput.maxLength = 512;
    keyInput.autocomplete = 'new-password';
    keyInput.placeholder = tt('runConfigAccountKey', 'API Key');
    keyInput.setAttribute('aria-label', tt('runConfigAccountKey', 'API Key'));
    const saveBtn = el(doc, 'button', 'rc-account-save primary', tt('runConfigAccountSave', '保存账户'));
    saveBtn.type = 'button';
    const importBtn = el(doc, 'button', 'rc-account-import', tt('airOfficialAcctAgyImport', '导入本机账号'));
    importBtn.type = 'button';
    show(importBtn, false);
    const cancelBtn = el(doc, 'button', 'rc-account-cancel', tt('runConfigCancel', '取消'));
    cancelBtn.type = 'button';
    form.append(nameInput, keyInput, saveBtn, importBtn, cancelBtn);
    show(form, false);

    const note = el(doc, 'p', 'rc-note');
    field.append(row, loginRow, form, note);

    function lane() {
      const cli = getCli();
      if (!ACCOUNT_CLIS.includes(cli)) return '';
      const provider = getProvider();
      // 挑了 MultiCC 线路或别家的原生线路时，opencode.ai 的 key 用不上，账户行就不摆出来。
      if (cli === 'opencode' && provider
        && !(isNativeLine(provider) && OPENCODE_ACCOUNT_LINES.includes(nativeLineId(provider)))) return '';
      return cli;
    }

    function applyAgyPayload(result) {
      const list = Array.isArray(result && result.accounts)
        ? result.accounts.filter(item => item && AGY_ID_RE.test(String(item.id || '')))
        : [];
      agyMeta = {
        active: (result && result.active) || null,
        local: (result && result.local) || null,
        cli: (result && result.cli) || null,
      };
      accountLists.set('agy', list);
      if (!isRemote) scope()?.updateAgyAccountsCache?.(result);
      return list;
    }

    function applyCodebuddyPayload(result) {
      const list = Array.isArray(result && result.accounts)
        ? result.accounts.filter(item => item && AGY_ID_RE.test(String(item.id || '')))
        : [];
      codebuddyMeta = {
        active: (result && result.active) || null,
        local: (result && result.local) || null,
      };
      accountLists.set('codebuddy', list);
      return list;
    }

    function title(account, cli = lane()) {
      const fallback = cli === 'agy'
        ? tt('airOfficialAcctAgyAccount', '反重力账号 {id}', { id: String(account.id).slice(0, 6) })
        : cli === 'codebuddy'
          ? `WorkBuddy 账号 ${String(account.id).slice(0, 6)}`
          : tt('runConfigAccountUnnamed', '账户 {id}', { id: String(account.id).slice(0, 6) });
      const name = account.label || fallback;
      if (cli === 'agy') {
        const suffix = account.loggedIn
          ? (account.email || tt('airOfficialAcctSignedIn', '已登录'))
          : tt('airOfficialAcctSignedOut', '未登录');
        return `${name} · ${suffix}`;
      }
      if (cli === 'codebuddy') {
        if (account.authType === 'api_key') {
          return [name, account.keyHint || 'API Key'].filter(Boolean).join(' · ');
        }
        const suffix = account.loggedIn
          ? (account.user || tt('airOfficialAcctSignedIn', '已登录'))
          : tt('airOfficialAcctSignedOut', '未登录');
        return `${name} · ${suffix}`;
      }
      return [name, account.keyHint].filter(Boolean).join(' · ');
    }

    function picked() {
      const cli = lane();
      const list = cli ? accountLists.get(cli) : null;
      return Array.isArray(list) ? list.find(account => account.id === accountPicks[cli]) || null : null;
    }

    function loadAccounts(cli, force = false) {
      if (!force && accountLists.has(cli)) return;
      if (cli === 'agy') {
        if (agyLoading) return;
        agyLoading = true;
        if (!accountLists.has('agy')) accountLists.set('agy', null);
        request('/api/agy/accounts', undefined, 'GET').then(
          result => { applyAgyPayload(result); },
          cause => { accountLists.set('agy', cause instanceof Error ? cause : new Error(String(cause))); },
        ).then(() => {
          agyLoading = false;
          if ((!isAlive || isAlive()) && lane() === 'agy') { render(); onChanged(); }
        });
        return;
      }
      if (cli === 'codebuddy') {
        if (codebuddyLoading) return;
        codebuddyLoading = true;
        if (!accountLists.has('codebuddy')) accountLists.set('codebuddy', null);
        request('/api/codebuddy/accounts', undefined, 'GET').then(
          result => { applyCodebuddyPayload(result); },
          cause => { accountLists.set('codebuddy', cause instanceof Error ? cause : new Error(String(cause))); },
        ).then(() => {
          codebuddyLoading = false;
          if ((!isAlive || isAlive()) && lane() === 'codebuddy') { render(); onChanged(); }
        });
        return;
      }
      accountLists.set(cli, null);
      request(`/api/cli-accounts/${encodeURIComponent(cli)}`, undefined, 'GET').then(
        result => { accountLists.set(cli, Array.isArray(result.accounts) ? result.accounts : []); },
        cause => { accountLists.set(cli, cause instanceof Error ? cause : new Error(String(cause))); },
      ).then(() => { if ((!isAlive || isAlive()) && lane() === cli) { render(); onChanged(); } });
    }

    function refreshCommandcodeLogin() {
      if (commandcodeLoginLoading) return;
      commandcodeLoginNotice = '';
      commandcodeLoginLoading = true;
      commandcodeLogin = null;
      request('/api/commandcode/auth/status', undefined, 'GET').then(
        result => { commandcodeLogin = result; },
        cause => { commandcodeLogin = cause instanceof Error ? cause : new Error(String(cause)); },
      ).then(() => {
        commandcodeLoginLoading = false;
        if ((!isAlive || isAlive()) && lane() === 'commandcode') render();
      });
    }

    function defaultOptionLabel(cli, known) {
      if (cli === 'codebuddy') {
        const activeId = codebuddyMeta && codebuddyMeta.active;
        if (activeId) {
          const activeAccount = known.find(item => item.id === activeId);
          const activeName = activeAccount
            ? (activeAccount.label || activeAccount.user || activeId.slice(0, 6))
            : activeId.slice(0, 6);
          return `跟随全局默认（${activeName}）`;
        }
        const localUser = codebuddyMeta && codebuddyMeta.local && codebuddyMeta.local.loggedIn && codebuddyMeta.local.user;
        return localUser ? `本机 WorkBuddy 登录（${localUser}）` : '本机 WorkBuddy 登录（默认）';
      }
      if (cli !== 'agy') return tt('runConfigAccountLocal', '本机 CLI 登录（默认）');
      const activeId = agyMeta && agyMeta.active;
      if (activeId) {
        const activeAccount = known.find(item => item.id === activeId);
        const activeName = activeAccount
          ? (activeAccount.label || activeAccount.email || activeId.slice(0, 6))
          : activeId.slice(0, 6);
        return `跟随全局默认（${activeName}）`;
      }
      const localEmail = agyMeta && agyMeta.local && agyMeta.local.loggedIn && agyMeta.local.email;
      return localEmail ? `本机 agy 登录（${localEmail}）` : '本机 agy 登录（默认）';
    }

    function render() {
      const currentCli = getCli();
      const cli = lane();
      void loadPinnedCatalog();
      show(field, !!cli);
      if (!cli) {
        show(form, false);
        show(loginLink, false);
        fixedStatus.textContent = providerless(currentCli)
          ? tt('runConfigStatusOwn', '使用 {name} 自己的账号', { name: cliLabel(currentCli) }) : '';
        return;
      }
      loadAccounts(cli);
      const list = accountLists.get(cli);
      const known = Array.isArray(list) ? list : [];
      const currentPick = accountPicks[cli] || '';
      // 会话选过、账户文件却没了：保存时改回默认登录，并且说出来 —— 否则下一轮
      // 服务端会拒绝启动（它不会悄悄换成本机账户扣费）。
      if (currentPick && Array.isArray(list) && !known.some(account => account.id === currentPick)) {
        accountPicks = { ...accountPicks, [cli]: null };
        accountTouched.add(cli);
        accountVanished = cli;
      }
      const requiresAccount = cli === 'agy' && agyMeta?.local?.disabled === true
        && !known.some(account => account.id === agyMeta.active);
      const first = option(doc, '', requiresAccount
        ? tt('airProviderPickAccount', '请选择账号') : defaultOptionLabel(cli, known));
      first.disabled = requiresAccount;
      const items = [first];
      for (const account of known) items.push(option(doc, account.id, title(account, cli)));
      if (accountPicks[cli] && !Array.isArray(list)) items.push(option(doc, accountPicks[cli], tt('runConfigAccountLoading', '加载中…')));
      items.push(option(doc, ACCOUNT_ADD_VALUE, tt('runConfigAccountAdd', '＋ 添加账户…')));
      select.replaceChildren(...items);
      select.value = accountPicks[cli] || '';
      select.disabled = !accountPicksReady;

      const account = picked();
      show(remove, !!account);
      show(keyInput, cli !== 'agy');
      keyInput.placeholder = cli === 'codebuddy'
        ? 'API Key（留空则创建独立 OAuth 登录账号）'
        : tt('runConfigAccountKey', 'API Key');
      show(importBtn, cli === 'agy' || cli === 'codebuddy');
      saveBtn.textContent = cli === 'agy'
        ? tt('airOfficialAcctAgyCreate', '新建账号')
        : cli === 'codebuddy'
          ? '新建／保存账号'
          : tt('runConfigAccountSave', '保存账户');

      show(loginRow, cli === 'commandcode' || cli === 'agy' || cli === 'codebuddy');
      if (cli === 'commandcode') {
        show(loginBtn, true);
        if (commandcodeLogin === undefined) refreshCommandcodeLogin();
        loginRefresh.disabled = commandcodeLoginLoading;
        loginRefresh.textContent = tt('runConfigAccountRefresh', '刷新登录状态');
        loginBtn.textContent = tt(commandcodeLogin && commandcodeLogin.credentialSaved ? 'runConfigAccountRelogin' : 'runConfigAccountLogin',
          commandcodeLogin && commandcodeLogin.credentialSaved ? '查看／登录官方账号' : '登录官方账号');
        loginStatus.textContent = commandcodeLogin instanceof Error
          ? tt('runConfigAccountLoginFailed', '无法读取登录状态，请重试。')
          : commandcodeLogin && commandcodeLogin.environmentKey
            ? tt('runConfigAccountLoginEnv', '当前默认使用环境变量中的 API Key，优先于本机账号。')
            : commandcodeLogin && commandcodeLogin.credentialSaved
              ? tt('runConfigAccountLoginSaved', '本机已保存登录：{name}（有效性以实际调用为准）', { name: commandcodeLogin.userName || 'Command Code' })
              : tt('runConfigAccountLoginMissing', '本机尚未保存官方账号登录。');
        if (commandcodeLoginLoading) loginStatus.textContent = tt('runConfigAccountLoading', '加载中…');
        if (commandcodeLoginNotice) loginStatus.textContent = commandcodeLoginNotice;
      } else if (cli === 'agy') {
        loginRefresh.disabled = agyLoading;
        loginRefresh.textContent = tt('runConfigAccountRefresh', '刷新登录状态');
        const agyCliMissing = !!(agyMeta && agyMeta.cli && agyMeta.cli.installed === false);
        const agyInstallCmd = (agyMeta && agyMeta.cli && agyMeta.cli.installCommand)
          || 'curl -fsSL https://antigravity.google/cli/install.sh | bash';
        // 终端登录已移除；agy 的登录统一走 Provider 面板的网页授权。
        show(loginBtn, false);
        if (requiresAccount && !account) {
          loginStatus.textContent = tt('airProviderLoginUnavailable', '本机登录已禁用，请选择其他账号或线路。');
        } else if (agyCliMissing && (!account || account.kind !== 'remote')) {
          loginStatus.textContent = tt(
            'airOfficialAcctAgyCliMissingRunConfig',
            '本机尚未安装 Antigravity CLI（agy），请先运行 {command} 安装（或在 Provider 面板一键安装）。',
            { command: agyInstallCmd },
          );
        } else if (account) {
          loginBtn.textContent = tt(account.loggedIn ? 'airOfficialAcctAgyRelogin' : 'airOfficialAcctAgyLogin',
            account.loggedIn ? '重新登录' : '登录');
          const expired = account.loggedIn && account.expiresAt && account.expiresAt <= Date.now();
          loginStatus.textContent = agyLoading
            ? tt('runConfigAccountLoading', '加载中…')
            : account.loggedIn
              ? `已登录：${account.email || account.label || account.id.slice(0, 6)}${expired ? '（凭据已过期）' : ''}`
              : '该账号尚未完成登录，请在 Provider 面板使用「网页授权登录」。';
        } else {
          const activeId = agyMeta && agyMeta.active;
          const activeAccount = activeId ? known.find(item => item.id === activeId) : null;
          loginStatus.textContent = agyLoading
            ? tt('runConfigAccountLoading', '加载中…')
            : activeId
              ? `当前全局默认：${activeAccount ? (activeAccount.label || activeAccount.email || activeId.slice(0, 6)) : activeId.slice(0, 6)}`
              : agyMeta && agyMeta.local && agyMeta.local.loggedIn
                ? `本机已登录：${agyMeta.local.email || 'Antigravity'}`
                : tt('airOfficialAcctAgyNoLocal', '本机还没有 agy 登录');
        }
      } else if (cli === 'codebuddy') {
        loginRefresh.disabled = codebuddyLoading;
        loginRefresh.textContent = tt('runConfigAccountRefresh', '刷新登录状态');
        const isApiKey = !!(account && account.authType === 'api_key');
        show(loginBtn, !isApiKey);
        if (account) {
          loginBtn.textContent = account.loggedIn ? '重新登录此账号' : '打开登录终端（/login）';
          loginStatus.textContent = codebuddyLoading
            ? tt('runConfigAccountLoading', '加载中…')
            : isApiKey
              ? `API Key 账户：${account.label || account.id.slice(0, 6)}${account.keyHint ? `（${account.keyHint}）` : ''}`
              : account.loggedIn
                ? `已登录（独立隔离目录）：${account.user || account.label || account.id.slice(0, 6)}`
                : '该账号尚未登录，点击「打开登录终端」后执行 /login 完成独立授权。';
        } else {
          loginBtn.textContent = (codebuddyMeta && codebuddyMeta.local && codebuddyMeta.local.loggedIn)
            ? '查看／重登本机账号' : '登录本机 WorkBuddy';
          loginStatus.textContent = codebuddyLoading
            ? tt('runConfigAccountLoading', '加载中…')
            : codebuddyMeta && codebuddyMeta.local && codebuddyMeta.local.loggedIn
              ? `本机已登录：${codebuddyMeta.local.user || 'WorkBuddy'}`
              : '本机 ~/.codebuddy 尚未检测到登录状态。';
        }
        if (codebuddyLoginNotice) loginStatus.textContent = codebuddyLoginNotice;
      }

      note.textContent = list instanceof Error
        ? tt('runConfigAccountLoadFailed', '账户列表加载失败')
        : requiresAccount
          ? tt('airProviderLoginUnavailable', '本机登录已禁用，请选择其他账号或线路。')
          : accountVanished === cli
          ? tt('runConfigAccountVanished', '之前选的账户已不存在，保存后改用本机 CLI 登录。')
          : cli === 'agy'
            ? '每个反重力账号使用独立 HOME（~/.gemini）隔离；此处选择仅作用于当前会话，留空则跟随全局默认。'
            : cli === 'codebuddy'
              ? '每个 WorkBuddy 账号使用独立 CODEBUDDY_CONFIG_DIR 目录隔离（也可填 API Key）；支持多账号并行对话互不串号。'
              : cli === 'opencode'
              ? tt('runConfigAccountHintOpencode', '添加时填 opencode.ai 的 API Key，Zen 与 Go 共用；只用于这个会话，不改本机配置。')
              : tt('runConfigAccountHintCommandcode', '官方账号通过登录按钮授权，选择“本机 CLI 登录”并保存后使用；影响所有复用本机登录的会话。添加 API Key 账户只用于所选会话。');
      fixedStatus.textContent = account
        ? tt('runConfigStatusAccount', '使用 {name} 账户「{account}」', { name: cliLabel(currentCli), account: account.label || String(account.id).slice(0, 6) })
        : providerless(currentCli) ? tt('runConfigStatusOwn', '使用 {name} 自己的账号', { name: cliLabel(currentCli) }) : '';
    }

    function setPick(cli, id) {
      accountPicks = { ...accountPicks, [cli]: id || null };
      accountTouched.add(cli);
      if (accountVanished === cli) accountVanished = '';
      if (cli === 'commandcode') commandcodeLoginNotice = '';
      if (cli === 'codebuddy') codebuddyLoginNotice = '';
      show(loginLink, false);
      render();
      onChanged();
    }

    loginRefresh.onclick = () => {
      const cli = lane();
      if (cli === 'agy') { loadAccounts('agy', true); render(); }
      else if (cli === 'codebuddy') { codebuddyLoginNotice = ''; loadAccounts('codebuddy', true); render(); }
      else { refreshCommandcodeLogin(); render(); }
    };
    loginBtn.onclick = () => {
      const cli = lane();
      if (cli === 'agy') return;
      if (cli === 'codebuddy') {
        const account = picked();
        const targetId = account ? account.id : 'local';
        const win = scope();
        const popup = win && typeof win.open === 'function' ? win.open('about:blank', '_blank') : null;
        if (popup) popup.opener = null;
        loginBtn.disabled = true;
        request(`/api/codebuddy/accounts/${encodeURIComponent(targetId)}/login`, {}).then(result => {
          const url = result.url || `/?id=${encodeURIComponent(result.sessionId)}`;
          loginLink.href = url;
          show(loginLink, true);
          if (popup) popup.location.replace((win && win.MultiCCMachineScope?.navigation(url)) || url);
          codebuddyLoginNotice = '在隔离登录终端执行 /login 完成授权，完成后点「刷新登录状态」。';
          if (lane() === 'codebuddy') render();
        }, cause => {
          if (popup) popup.close();
          codebuddyLoginNotice = cause.message;
          if (lane() === 'codebuddy') render();
        }).then(() => { loginBtn.disabled = false; });
        return;
      }
      const win = scope();
      const popup = win && typeof win.open === 'function' ? win.open('about:blank', '_blank') : null;
      if (popup) popup.opener = null;
      loginBtn.disabled = true;
      request('/api/commandcode/auth/login', {}).then(result => {
        const url = `/?id=${encodeURIComponent(result.sessionId)}`;
        loginLink.href = url;
        show(loginLink, true);
        if (popup) popup.location.replace((win && win.MultiCCMachineScope?.navigation(url)) || url);
        commandcodeLoginNotice = tt('runConfigAccountLoginHint', '在登录终端完成浏览器授权，回来点击“刷新登录状态”。远程访问时，请在运行 MultiCC 的电脑上完成授权。');
        if (lane() === 'commandcode') render();
      }, cause => {
        if (popup) popup.close();
        commandcodeLoginNotice = cause.message;
        if (lane() === 'commandcode') render();
      }).then(() => { loginBtn.disabled = false; });
    };

    select.onchange = () => {
      const cli = lane();
      if (!cli) return;
      if (select.value === ACCOUNT_ADD_VALUE) {
        select.value = accountPicks[cli] || '';
        show(form, true);
        nameInput.focus();
        return;
      }
      setPick(cli, select.value);
    };
    cancelBtn.onclick = () => {
      nameInput.value = '';
      keyInput.value = '';
      show(form, false);
      render();
    };
    saveBtn.onclick = () => {
      const cli = lane();
      if (!cli) return;
      if (cli === 'agy') {
        const before = new Set((Array.isArray(accountLists.get('agy')) ? accountLists.get('agy') : []).map(item => item.id));
        saveBtn.disabled = importBtn.disabled = true;
        request('/api/agy/accounts', { label: nameInput.value }).then(result => {
          const list = applyAgyPayload(result);
          const created = list.find(item => !before.has(item.id)) || list[list.length - 1] || null;
          nameInput.value = '';
          show(form, false);
          if (lane() === 'agy' && created) {
            setPick('agy', created.id);
            note.textContent = '账号已创建，请在 Provider 面板使用「网页授权登录」完成登录。';
          }
        }, cause => { note.textContent = cause.message; })
          .then(() => { saveBtn.disabled = importBtn.disabled = false; });
        return;
      }
      if (cli === 'codebuddy') {
        saveBtn.disabled = importBtn.disabled = true;
        const payload = { label: nameInput.value };
        const apiKey = keyInput.value.trim();
        if (apiKey) payload.apiKey = apiKey;
        request('/api/codebuddy/accounts', payload).then(result => {
          const list = applyCodebuddyPayload(result);
          const created = result.account || list[list.length - 1] || null;
          nameInput.value = '';
          keyInput.value = '';
          show(form, false);
          if (lane() === 'codebuddy' && created) {
            setPick('codebuddy', created.id);
            if (created.authType !== 'api_key') {
              codebuddyLoginNotice = '独立账号已创建，点击「打开登录终端（/login）」完成授权。';
              render();
            }
          }
        }, cause => { note.textContent = cause.message; })
          .then(() => { saveBtn.disabled = importBtn.disabled = false; });
        return;
      }
      const apiKey = keyInput.value.trim();
      if (!apiKey) {
        note.textContent = tt('runConfigAccountKeyRequired', '先填 API Key。');
        keyInput.focus();
        return;
      }
      saveBtn.disabled = true;
      request(`/api/cli-accounts/${encodeURIComponent(cli)}`, { label: nameInput.value, apiKey }).then(result => {
        const list = accountLists.get(cli);
        accountLists.set(cli, [...(Array.isArray(list) ? list : []), result.account]);
        nameInput.value = '';
        keyInput.value = '';
        show(form, false);
        if (lane() === cli) setPick(cli, result.account.id);
      }, cause => { note.textContent = cause.message; })
        .then(() => { saveBtn.disabled = false; });
    };
    importBtn.onclick = () => {
      const cli = lane();
      if (cli !== 'agy' && cli !== 'codebuddy') return;
      if (cli === 'codebuddy') {
        saveBtn.disabled = importBtn.disabled = true;
        request('/api/codebuddy/accounts/import', { label: nameInput.value }).then(result => {
          const list = applyCodebuddyPayload(result);
          const created = result.account || list[list.length - 1] || null;
          nameInput.value = '';
          keyInput.value = '';
          show(form, false);
          if (lane() === 'codebuddy' && created) setPick('codebuddy', created.id);
        }, cause => { note.textContent = cause.message; })
          .then(() => { saveBtn.disabled = importBtn.disabled = false; });
        return;
      }
      const before = new Set((Array.isArray(accountLists.get('agy')) ? accountLists.get('agy') : []).map(item => item.id));
      saveBtn.disabled = importBtn.disabled = true;
      request('/api/agy/accounts/import', { label: nameInput.value }).then(result => {
        const list = applyAgyPayload(result);
        const created = list.find(item => !before.has(item.id)) || list[list.length - 1] || null;
        nameInput.value = '';
        show(form, false);
        if (lane() === 'agy' && created) setPick('agy', created.id);
      }, cause => { note.textContent = cause.message; })
        .then(() => { saveBtn.disabled = importBtn.disabled = false; });
    };
    for (const input of [nameInput, keyInput]) {
      input.onkeydown = event => {
        if (event.key !== 'Enter') return;
        event.preventDefault();
        saveBtn.click();
      };
    }
    remove.onclick = () => {
      const cli = lane();
      const account = picked();
      if (!cli || !account) return;
      const confirmFn = scope() && typeof scope().confirm === 'function' ? scope().confirm : (typeof confirm === 'function' ? confirm : null);
      const confirmed = !confirmFn || confirmFn(tt('runConfigAccountDeleteConfirm',
        '删除账户「{name}」？选了它的会话都会改回本机 CLI 登录。', { name: title(account, cli) }));
      if (!confirmed) return;
      remove.disabled = true;
      const deleteUrl = cli === 'agy'
        ? `/api/agy/accounts/${encodeURIComponent(account.id)}`
        : cli === 'codebuddy'
          ? `/api/codebuddy/accounts/${encodeURIComponent(account.id)}`
          : `/api/cli-accounts/${encodeURIComponent(cli)}/${encodeURIComponent(account.id)}`;
      request(deleteUrl, undefined, 'DELETE').then(result => {
        if (cli === 'agy' && result && Array.isArray(result.accounts)) {
          applyAgyPayload(result);
        } else if (cli === 'codebuddy' && result && Array.isArray(result.accounts)) {
          applyCodebuddyPayload(result);
        } else {
          const list = accountLists.get(cli);
          accountLists.set(cli, (Array.isArray(list) ? list : []).filter(item => item.id !== account.id));
        }
        accountPicks = { ...accountPicks, [cli]: null };
        show(loginLink, false);
        render();
        onChanged();
      }, cause => { note.textContent = cause.message; })
        .then(() => { remove.disabled = false; });
    };

    return {
      field,
      render,
      picked,
      title,
      patch() {
        const cli = lane();
        return cli && accountTouched.has(cli) ? { [cli]: accountPicks[cli] || null } : null;
      },
      get agyCatalog() { return pinnedCatalog; }, loadPinnedCatalog,
      awaitingAgy(cli) {
        return cli === 'agy' && (!accountPicksReady || loadingCatalog || (accountPicks.agy && accountPicks.agy !== catalogAccount));
      },
      effortOptions(ai, cli, model) {
        const id = cli === 'agy' && accountPicks.agy;
        return ai.effortOptions(cli, model || (id && pinnedCatalog?.current?.model), id
          ? scope()?.MultiCCProviderCatalog?.agyAccountEfforts(id) : undefined);
      },
      draftPicks() {
        const picks = Object.fromEntries(Object.entries(accountPicks).filter(([, id]) => id));
        return Object.keys(picks).length ? picks : null;
      },
      agyChipLabel() {
        const list = accountLists.get('agy');
        const known = Array.isArray(list) ? list : [];
        const format = account => {
          if (!account) return '';
          const id = String(account.id || '').trim();
          const label = String(account.label || '').trim();
          if (label && label !== id) return label;
          const email = String(account.email || '').trim();
          if (email) return email;
          return id ? `账号 ${id.slice(0, 6)}` : '';
        };
        const pinned = String(accountPicks.agy || '').trim();
        if (pinned) {
          const hit = known.find(item => item.id === pinned);
          return hit ? format(hit) : `账号 ${pinned.slice(0, 6)}`;
        }
        const activeId = agyMeta && agyMeta.active ? String(agyMeta.active).trim() : '';
        if (activeId) {
          const active = known.find(item => item.id === activeId);
          return active ? format(active) : `账号 ${activeId.slice(0, 6)}`;
        }
        const localEmail = agyMeta && agyMeta.local && agyMeta.local.loggedIn && String(agyMeta.local.email || '').trim();
        if (localEmail) return localEmail;
        if (known.length > 0) return '本机默认';
        return '';
      },
      boot() {
        if (accountPicksReady) return;
        request(`/api/sessions/${encodeURIComponent(entry.sessionId)}`, undefined, 'GET').then(
          detail => { accountPicks = { ...(detail && detail.cliAccounts || {}), ...accountPicks }; },
          () => { /* 读不到现值：只写用户动过的车道，保持安全 */ },
        ).then(() => { accountPicksReady = true; render(); if (lane() === 'agy' && !accountPicks.agy) onModelCatalog?.(); onChanged(); });
      },
    };
  }

  function createJevPanel(doc, { dom, tt, editor, initial, routingKey }) {
    const { el, show, segment, segButton } = dom;
    const gateways = (editor && editor.ROUTING_GATEWAYS) || ['vercel', 'openrouter', 'typesafe', 'custom'];
    const infoTable = (editor && editor.ROUTING_GATEWAY_INFO) || {};
    const customGateway = (editor && editor.CUSTOM_ROUTING_GATEWAY) || 'custom';
    const customModel = (editor && editor.CUSTOM_ROUTING_MODEL) || 'jev-latest';

    const box = el(doc, 'div', 'rc-jev');
    const line = el(doc, 'div', 'rc-jev-line');
    const dot = el(doc, 'span', 'rc-dot');
    const status = el(doc, 'b', 'rc-jev-status');
    const detail = el(doc, 'span', 'rc-jev-detail');
    const actions = el(doc, 'span', 'rc-jev-actions');
    const testButton = el(doc, 'button', 'rc-link rc-jev-test', tt('runConfigJevTest', '测试连接'));
    const changeButton = el(doc, 'button', 'rc-link rc-jev-change', tt('runConfigJevChange', '编辑连接'));
    testButton.type = 'button'; changeButton.type = 'button';
    actions.append(testButton, changeButton);
    line.append(dot, status, detail, actions);

    const form = el(doc, 'div', 'rc-jev-form');
    const gatewayRow = el(doc, 'div', 'rc-field');
    gatewayRow.append(el(doc, 'span', null, tt('runConfigJevGateway', '网关')));
    const gatewaySeg = segment(doc, 'rc-jev-gateways', tt('runConfigJevGateway', '网关'));
    const gatewayButtons = new Map();
    for (const name of gateways) {
      gatewayButtons.set(name, segButton(doc, gatewaySeg, `rc-gw-${name}`, editor?.routingGatewayLabel(name) || name));
    }
    gatewayRow.append(gatewaySeg);

    const endpointField = el(doc, 'label', 'rc-field');
    endpointField.append(el(doc, 'span', null, tt('runConfigJevEndpoint', '接口地址')));
    const endpointInput = el(doc, 'input');
    endpointInput.inputMode = 'url'; endpointInput.placeholder = 'https://…';
    endpointField.append(endpointInput);

    const modelField = el(doc, 'label', 'rc-field');
    modelField.append(el(doc, 'span', null, tt('runConfigJevModel', '模型名')));
    const modelInput = el(doc, 'input');
    modelInput.placeholder = customModel;
    modelField.append(modelInput);

    const keyField = el(doc, 'label', 'rc-field');
    keyField.append(el(doc, 'span', null, tt('runConfigJevKey', 'API 密钥')));
    const keyInput = el(doc, 'input');
    keyInput.type = 'password'; keyInput.autocomplete = 'off';
    keyField.append(keyInput);

    const keyHelp = el(doc, 'p', 'rc-fine');
    const result = el(doc, 'p', 'rc-jev-result');
    const keyActions = el(doc, 'div', 'rc-jev-key-actions');
    const keySave = el(doc, 'button', 'primary rc-jev-key-save', tt('runConfigJevSaveTest', '保存并测试'));
    keySave.type = 'button';
    keyActions.append(keySave);
    form.append(gatewayRow, endpointField, modelField, keyField, keyActions, keyHelp);
    result.setAttribute('role', 'status');

    let gateway = editor?.routingGatewayOf(initial?.gateway) || 'vercel';
    const savedGateway = gateway;
    endpointInput.value = initial?.endpoint || '';
    modelInput.value = initial?.model || '';
    let customModelValue = savedGateway === customGateway ? modelInput.value : '';
    let keyState = 'unknown';
    let formOpen = false;
    let generation = 0;
    let targetRevision = 0;

    function keyName() {
      const info = infoTable[gateway];
      return (gateway === savedGateway && initial?.apiKeyName) || info?.keyName || `${gateway}-jev-key`;
    }

    function setChecked() {
      for (const [name, node] of gatewayButtons) node.setAttribute('aria-checked', String(name === gateway));
      const custom = gateway === customGateway;
      show(endpointField, custom);
      show(modelField, custom);
    }

    function setResult(text, tone) {
      result.textContent = text || '';
      result.classList.remove('good', 'bad');
      if (tone) result.classList.add(tone);
      show(result, !!text);
    }

    function render() {
      box.classList.remove('ok', 'missing');
      const canSave = !!routingKey && typeof routingKey.save === 'function';
      const canTest = !!routingKey && typeof routingKey.test === 'function';
      const present = keyState === 'present';
      if (!routingKey) {
        status.textContent = tt('runConfigJevUnavailable', 'Jev 判断难度');
        detail.textContent = tt('runConfigJevVaultOnly', 'key 从本机保险箱条目「{name}」读取。', { name: keyName() });
      } else if (keyState === 'checking' || keyState === 'unknown') {
        status.textContent = tt('runConfigJevChecking', '正在检查 JEV 密钥…');
        detail.textContent = '';
      } else if (present) {
        box.classList.add('ok');
        status.textContent = tt('runConfigJevReady', '已保存 JEV 密钥');
        detail.textContent = ` · ${editor?.routingGatewayLabel(gateway) || gateway}`;
      } else {
        box.classList.add('missing');
        status.textContent = tt('runConfigJevMissing', '连接 JEV 判定服务');
        detail.textContent = keyState === 'error'
          ? tt('runConfigJevCheckFailed', ' · 暂时无法读取密钥状态')
          : tt('runConfigJevKeyMissingDetail', ' · 选择网关，填入该服务的 API 密钥');
      }
      const formVisible = canSave && (formOpen || keyState === 'missing' || keyState === 'error');
      show(form, formVisible);
      show(changeButton, canSave && present);
      show(testButton, canTest && present);
      keyHelp.textContent = tt('runConfigJevKeyHelp', 'API 密钥保存在本机的密钥保险箱（{name}）。', { name: keyName() });
      keyInput.placeholder = (infoTable[gateway] && infoTable[gateway].placeholder) || 'sk-…';
    }

    function check() {
      if (!routingKey || typeof routingKey.check !== 'function') return Promise.resolve();
      const current = ++generation;
      keyState = 'checking'; render();
      return Promise.resolve().then(() => routingKey.check(keyName())).then(present => {
        if (current !== generation) return;
        keyState = present ? 'present' : 'missing';
        render();
      }, () => {
        if (current !== generation) return;
        keyState = 'error'; render();
      });
    }

    function testRequest() {
      return {
        apiKeyName: keyName(),
        gateway,
        ...(gateway === customGateway ? {
          endpoint: endpointInput.value.trim(),
        } : {}),
        model: modelInput.value.trim(),
      };
    }

    function describeFailure(body) {
      const code = String((body && body.code) || '');
      const httpStatus = Number(body && body.status) || 0;
      if (code === 'invalid_routing_target') return tt('runConfigJevErrTarget', '请检查网关地址和模型名。');
      if (code === 'jev_key_missing') return tt('runConfigJevErrKeyMissing', '请先保存该网关的 API 密钥。');
      if (httpStatus === 401 || httpStatus === 403) return tt('runConfigJevErrKeyInvalid', 'API 密钥无效或无权调用 JEV，请到网关检查权限。');
      if (code === 'jev_timeout') return tt('runConfigJevErrTimeout', 'Jev 超时没有回应，稍后再试。');
      if (code === 'jev_network') return tt('runConfigJevErrNetwork', '连不上网关，检查网络或代理。');
      if (code === 'test_unavailable') return tt('runConfigJevErrUnavailable', '服务端还没有测试接口：重启 multicc 后再试。');
      const detail = body && body.detail ? ` · ${String(body.detail).slice(0, 160)}` : '';
      return tt('runConfigJevErrOther', '测试失败：{code}', { code: code || 'unknown' }) + detail;
    }

    function runTest() {
      if (!routingKey || typeof routingKey.test !== 'function') return Promise.resolve();
      const current = generation;
      const revision = targetRevision;
      const body = testRequest();
      const endpointError = body.gateway === customGateway && editor?.customEndpointError(body.endpoint);
      if (endpointError) { setResult(endpointError, 'bad'); return Promise.resolve(); }
      const sample = tt('runConfigJevSample', '把 README 里的一个错别字改掉');
      testButton.disabled = true;
      setResult(tt('runConfigJevTesting', '正在请 Jev 判断…'), '');
      return Promise.resolve().then(() => routingKey.test({ ...body, text: sample })).then(outcome => {
        if (current !== generation || revision !== targetRevision) return;
        if (outcome && outcome.ok) {
          setResult(tt('runConfigJevTestOk', '✓ 连通了（{ms} ms）', { ms: Math.round(Number(outcome.latencyMs) || 0) }), 'good');
          return;
        }
        if (outcome && outcome.code === 'jev_key_missing') keyState = 'missing';
        if (outcome && (outcome.status === 401 || outcome.status === 403)) formOpen = true;
        render();
        setResult(describeFailure(outcome), 'bad');
      }, error => {
        if (current !== generation || revision !== targetRevision) return;
        setResult(describeFailure({ code: 'request_failed', detail: error && error.message }), 'bad');
      }).finally(() => { testButton.disabled = false; });
    }

    function saveKey() {
      if (!routingKey || typeof routingKey.save !== 'function') return Promise.resolve();
      const value = keyInput.value.trim();
      keyInput.value = '';
      if (!value) { setResult(tt('runConfigJevKeyEmpty', '请填入 API 密钥，或用「测试连接」检查已保存的密钥。'), 'bad'); return Promise.resolve(); }
      const current = ++generation;
      const name = keyName();
      const target = gateway;
      keySave.disabled = true;
      setResult(tt('runConfigJevKeySaving', '正在保存…'), '');
      return Promise.resolve().then(() => routingKey.save(name, value, { gateway: target })).then(() => {
        if (current !== generation) return null;
        keyState = 'present';
        formOpen = false;
        setResult('', '');
        render();
        return runTest();
      }, error => {
        if (current !== generation) return;
        setResult(tt('runConfigJevKeySaveFailed', '保存失败：{reason}', { reason: (error && error.message) || '' }), 'bad');
      }).finally(() => { keySave.disabled = false; });
    }

    for (const [name, button] of gatewayButtons) {
      button.onclick = () => {
        if (name === gateway) return;
        const previous = gateway;
        gateway = name;
        if (previous === customGateway) customModelValue = modelInput.value;
        modelInput.value = gateway === customGateway ? customModelValue
          : gateway === savedGateway ? initial?.model || '' : '';
        formOpen = true;
        keyInput.value = '';
        keyState = 'unknown';
        setResult('', '');
        setChecked();
        check();
      };
    }
    changeButton.onclick = () => { formOpen = !formOpen; render(); if (formOpen) keyInput.focus(); };
    testButton.onclick = () => runTest();
    keySave.onclick = () => saveKey();
    for (const field of [endpointInput, modelInput]) field.addEventListener('input', () => {
      ++targetRevision;
      setResult('', '');
    });
    keyInput.addEventListener('keydown', event => {
      if (event.key !== 'Enter') return;
      event.preventDefault();
      saveKey();
    });

    setChecked();
    setResult('', '');
    check();
    box.append(line, form, result);
    return {
      element: box,
      read: testRequest,
    };
  }

  // 智能切换「排除模式」列表：默认使用全部原始线路，用户只需点选排除不用的线路。
  function createSmartExcludeList({ host, el, mark, tt, onToggle, onRestoreAll }) {
    const doc = host.ownerDocument;
    const bar = el(doc, 'div', 'rc-exclude-bar');
    const summary = el(doc, 'span', 'rc-exclude-summary');
    const restoreBtn = el(doc, 'button', 'rc-exclude-restore', tt('runConfigExcludeRestoreAll', '全部参与'));
    restoreBtn.type = 'button';
    restoreBtn.hidden = true;
    restoreBtn.onclick = () => onRestoreAll?.();
    bar.append(summary, restoreBtn);
    const search = el(doc, 'input', 'rc-search rc-exclude-search');
    search.type = 'search';
    search.hidden = true;
    search.placeholder = tt('runConfigExcludeSearch', '筛选线路…');
    search.setAttribute('aria-label', search.placeholder);
    const list = el(doc, 'div', 'rc-exclude-list');
    host.append(bar, search, list);
    let lastState = null;
    search.oninput = () => { if (lastState) paint(lastState); };

    function paint(state) {
      lastState = state;
      const items = Array.isArray(state.items) ? state.items : [];
      const activeCount = items.filter(item => !item.excluded).length;
      const excludedCount = items.length - activeCount;
      summary.textContent = state.loading && !items.length
        ? tt('runConfigLoading', '正在读取线路…')
        : excludedCount > 0
          ? tt('runConfigExcludeSummaryWithOff', '共 {total} 条原始线路 · 已参与 {active} 条 · 已排除 {excluded} 条（模型与强度由 AI 决定）',
            { total: items.length, active: activeCount, excluded: excludedCount })
          : tt('runConfigExcludeSummaryAll', '共 {total} 条原始线路 · 全部参与（点击可排除不用的线路；模型与强度由 AI 决定）',
            { total: items.length });
      restoreBtn.hidden = excludedCount === 0;
      search.hidden = !search.value && items.length <= 8;
      const needle = search.value.trim().toLowerCase();
      const filtered = items.filter(item => !needle
        || `${item.label} ${item.cliLabel} ${item.model || ''}`.toLowerCase().includes(needle));
      const keepScroll = list.scrollTop;
      list.replaceChildren();
      if (!filtered.length) {
        list.append(el(doc, 'p', 'rc-faint', state.loading
          ? tt('runConfigLoading', '正在读取线路…')
          : items.length
            ? tt('runConfigExcludeNoMatch', '没有匹配的线路')
            : tt('runConfigExcludeEmpty', '暂无可用的原始线路，请先添加 Provider')));
        return;
      }
      let currentGroup = '';
      for (const item of filtered) {
        if (item.cli !== currentGroup) {
          currentGroup = item.cli;
          const head = el(doc, 'div', 'rc-picker-group');
          head.append(mark(doc, item.cli, 's'), el(doc, 'span', null, item.cliLabel || item.cli));
          list.append(head);
        }
        const btn = el(doc, 'button', `rc-exclude-item${item.excluded ? ' is-excluded' : ''}`);
        btn.type = 'button';
        btn.dataset.key = item.key;
        btn.dataset.cli = item.cli;
        btn.dataset.providerId = item.providerId;
        btn.setAttribute('aria-pressed', String(!!item.excluded));
        const check = el(doc, 'span', 'rc-exclude-check', item.excluded ? '✕' : '✓');
        const name = el(doc, 'span', 'rc-picker-name', item.label);
        btn.append(check, name);
        if (item.badge) btn.append(item.badge);
        const stateTag = el(doc, 'span', 'rc-exclude-state', item.excluded
          ? tt('runConfigExcludeStateOff', '已排除')
          : tt('runConfigExcludeStateOn', '参与'));
        btn.append(stateTag);
        btn.onclick = () => onToggle?.(item.key);
        list.append(btn);
      }
      if (state.loading) {
        list.append(el(doc, 'p', 'rc-faint', tt('runConfigExcludeLoadingMore', '正在读取其他 CLI 线路…')));
      }
      list.scrollTop = keepScroll;
    }

    return { update: paint };
  }

  const BORROWED_ONLY_CLIS = Object.freeze(new Set(['zcode', 'kimi']));

  // 主 CLI 配原始 provider：managed provider 只归属自身 appType 对应的主 CLI
  // （claude / codex），不向 zcode / kimi / dsh / grok / opencode 重复展开借用条目。
  function isOriginalProviderForCli(provider, cli) {
    if (!provider || typeof provider !== 'object' || provider.builtinSource) return false;
    const lane = String(cli || '').trim();
    const appType = String(provider.appType || '').trim();
    if (lane === 'claude' || lane === 'claude-exp') return !appType || appType === 'claude';
    if (lane === 'codex' || lane === 'codex-exp') return appType === 'codex';
    return false;
  }

  const SMART_RULE_PRESETS = Object.freeze([
    {
      id: 'prefer_subscription',
      labelKey: 'runConfigSmartPresetSubLabel',
      labelFallback: '优先用包月订阅',
      promptKey: 'runConfigSmartPresetSubPrompt',
      promptFallback: '优先消耗官方包月订阅额度，订阅额度紧张或限流时再使用按量付费的 API Key 或中转站。',
    },
    {
      id: 'relay_first',
      labelKey: 'runConfigSmartPresetRelayLabel',
      labelFallback: '先用中转 / 快到期额度',
      promptKey: 'runConfigSmartPresetRelayPrompt',
      promptFallback: '优先用完第三方中转站或即将到期的额度，把官方主力订阅额度留到后面用。',
    },
    {
      id: 'coding_flagship',
      labelKey: 'runConfigSmartPresetCodeLabel',
      labelFallback: '写代码优先主力模型',
      promptKey: 'runConfigSmartPresetCodePrompt',
      promptFallback: '编写代码、排查 Bug 与架构设计优先选择高智能主力模型；普通问答与总结优先用更省额度的线路。',
    },
    {
      id: 'save_on_simple',
      labelKey: 'runConfigSmartPresetCheapLabel',
      labelFallback: '简单问题省着用',
      promptKey: 'runConfigSmartPresetCheapPrompt',
      promptFallback: '简单查询、翻译和短回复尽量用轻量或低成本模型，把高配模型额度留给复杂多步骤任务。',
    },
    {
      id: 'high_quota_first',
      labelKey: 'runConfigSmartPresetQuotaLabel',
      labelFallback: '优先余量充裕账号',
      promptKey: 'runConfigSmartPresetQuotaPrompt',
      promptFallback: '同类线路有多个时，优先挑选剩余额度高、距限流较远的账号，避免单一账号频繁触发限流。',
    },
  ]);

  function smartRuleHasPreset(currentText, promptText) {
    const target = String(promptText || '').trim();
    if (!target) return false;
    return String(currentText || '').includes(target);
  }

  function toggleSmartRulePreset(currentText, promptText, maxLen = 1000) {
    const target = String(promptText || '').trim();
    const raw = String(currentText || '');
    if (!target) return raw;
    if (raw.includes(target)) {
      const lines = raw.split(/\r?\n/).map(line => line.trim()).filter(line => line && line !== target);
      return lines.join('\n');
    }
    const base = raw.trim();
    const combined = base ? `${base}\n${target}` : target;
    return combined.slice(0, maxLen);
  }

  function createSmartSection({ doc, el, option, segment, segButton, show, tt, request, isAlive, onPreference, onEvaluator, onReeval, onPoolMode, onCustomRules }) {
    const smartBox = el(doc, 'div', 'rc-smart-box');
    const prefRow = el(doc, 'div', 'rc-tier-row');
    prefRow.append(el(doc, 'span', null, tt('runConfigSmartPrefLabel', '策略偏好')));
    const prefSeg = segment(doc, 'rc-smart-prefs', tt('runConfigSmartPrefLabel', '策略偏好'));
    const prefQuality = segButton(doc, prefSeg, 'rc-pref-quality', tt('runConfigSmartPrefQuality', '质量优先'), tt('runConfigSmartPrefQualityHint', '优先高智能模型与高强度'));
    const prefBalanced = segButton(doc, prefSeg, 'rc-pref-balanced', tt('runConfigSmartPrefBalanced', '均衡（推荐）'), tt('runConfigSmartPrefBalancedHint', '按任务难度匹配智能与额度'));
    const prefSaver = segButton(doc, prefSeg, 'rc-pref-saver', tt('runConfigSmartPrefSaver', '省额度'), tt('runConfigSmartPrefSaverHint', '优先低耗档位并保护紧张额度'));
    prefRow.append(prefSeg);
    const evalRow = el(doc, 'label', 'rc-tier-row rc-evaluator-row');
    evalRow.append(el(doc, 'span', null, tt('runConfigSmartEvalLabel', '怎么判断任务难度')));
    const evalSelect = el(doc, 'select', 'rc-select');
    for (const [value, label] of [
      ['aux', tt('runConfigSmartEvalAssistant', '用 AI 助手里的模型（默认）')],
      ['jev', tt('runConfigSmartEvalJev', '用 JEV 专用判定服务')],
      ['local', tt('runConfigSmartEvalLocal', '只用本地规则')],
    ]) evalSelect.append(option(doc, value, label));
    const evalHint = el(doc, 'p', 'rc-fine rc-evaluator-hint');
    evalHint.id = 'rc-evaluator-hint';
    evalSelect.setAttribute('aria-describedby', evalHint.id);
    evalRow.append(evalSelect);
    const rulesBox = el(doc, 'label', 'rc-smart-rules');
    rulesBox.append(el(doc, 'span', null, tt('runConfigSmartRulesLabel', '自定义选线规则（可选）')));
    const rulesInput = el(doc, 'textarea', 'rc-smart-rules-input');
    rulesInput.id = 'rc-smart-rules';
    rulesInput.rows = 2;
    rulesInput.maxLength = 1000;
    rulesInput.placeholder = tt('runConfigSmartRulesPlaceholder', '例如：优先用完中转站的额度，再用官方账号');
    const rulesHint = el(doc, 'p', 'rc-fine', tt('runConfigSmartRulesHint', '写给 AI 的额外选线要求，最多 1000 字。只在 AI 判断开启时生效；额度耗尽、线路异常等硬性限制不会被它覆盖。'));
    rulesBox.append(rulesInput, rulesHint);
    const reevalRow = el(doc, 'div', 'rc-tier-row');
    reevalRow.append(el(doc, 'span', null, tt('runConfigSmartReevalLabel', '任务中重评')));
    const reevalSelect = el(doc, 'select', 'rc-select');
    for (const [ms, label] of [
      [24 * 60 * 60 * 1000, '24 小时无活动后重评（推荐，保护缓存）'],
      [12 * 60 * 60 * 1000, '12 小时后重评'],
      [6 * 60 * 60 * 1000, '6 小时后重评'],
      [60 * 60 * 1000, '1 小时后重评'],
      [0, '每轮都重新智能评估'],
    ]) reevalSelect.append(option(doc, String(ms), label));
    reevalRow.append(reevalSelect);
    const aiNote = el(doc, 'p', 'rc-fine rc-smart-ai-note',
      tt('runConfigSmartAiFullNote', '模型与推理强度均由 AI 根据模型智能表、effort 表与当前额度自动决定，无需逐行手动挑选。'));
    const catalogBar = el(doc, 'div', 'rc-smart-catalog');
    const catalogStatus = el(doc, 'span', 'rc-smart-catalog-status', tt('runConfigCatalogLoading', '智能表与多语言规则：读取中…'));
    const catalogSyncBtn = el(doc, 'button', 'rc-smart-catalog-sync', tt('runConfigCatalogSync', '同步 GitHub 智能表与规则'));
    catalogSyncBtn.type = 'button';
    catalogBar.append(catalogStatus, catalogSyncBtn);
    // 预置常用选线提示词：小白不用自己绞尽脑汁写规则，点一下直接写入/移除 customRules。
    const presetRow = el(doc, 'div', 'rc-smart-presets');
    presetRow.append(el(doc, 'span', 'rc-smart-presets-label', tt('runConfigSmartPresetsLabel', '常用选线规则（点击一键启用）')));
    const presetChipHost = el(doc, 'div', 'rc-smart-preset-chips');
    const presetEntries = SMART_RULE_PRESETS.map(item => {
      const prompt = tt(item.promptKey, item.promptFallback);
      const chip = el(doc, 'button', 'rc-smart-preset-chip', tt(item.labelKey, item.labelFallback));
      chip.type = 'button';
      chip.dataset.smartRulePreset = item.id;
      chip.title = prompt;
      chip.setAttribute('aria-pressed', 'false');
      presetChipHost.append(chip);
      return { chip, prompt };
    });
    presetRow.append(presetChipHost);

    // 小白友好分层（全局智能设置与聊天页「自动挑选 → 智能切换」共用同一组件）：
    // 策略偏好 + 常用预置规则放顶层直出，判定器 / JEV / 自定义规则文本框 / 重评间隔 / 智能表统一收进可展开折页。
    const advancedFold = el(doc, 'details', 'rc-smart-advanced');
    const advancedSummary = el(doc, 'summary', 'rc-smart-advanced-summary');
    const advancedBadge = el(doc, 'span', 'rc-smart-adv-badge', tt('airGlobalSmartAdvancedHint', '默认已配好，按需展开'));
    advancedSummary.append(
      el(doc, 'span', null, tt('airGlobalSmartAdvancedSummary', '进阶判定设置（判定模型 / JEV / 自定义规则 / 重评间隔 / 智能表）')),
      advancedBadge,
    );
    const advancedBody = el(doc, 'div', 'rc-smart-advanced-body');
    advancedBody.append(evalRow, evalHint, rulesBox, reevalRow, aiNote, catalogBar);
    advancedFold.append(advancedSummary, advancedBody);
    smartBox.append(prefRow, presetRow, advancedFold);

    const poolModeBar = el(doc, 'div', 'rc-smart-pool-mode');
    poolModeBar.append(el(doc, 'span', 'rc-field-label', tt('runConfigSmartPoolModeLabel', '选线方式')));
    const poolModeSeg = segment(doc, 'rc-pool-modes', tt('runConfigSmartPoolModeLabel', '选线方式'));
    const modeExclude = segButton(doc, poolModeSeg, 'rc-pool-mode-exclude', tt('runConfigPoolModeExclude', '排除模式（推荐）'), tt('runConfigPoolModeExcludeHint', '默认用全部原始线路，点选排除不用的'));
    const modeInclude = segButton(doc, poolModeSeg, 'rc-pool-mode-include', tt('runConfigPoolModeInclude', '手动指定'), tt('runConfigPoolModeIncludeHint', '只使用手动添加的原始线路'));
    poolModeBar.append(poolModeSeg);

    let catalogMetaLoaded = false;
    function renderCatalogStatus(info) {
      if (!info || info.ok === false) {
        catalogStatus.textContent = info?.error
          ? tt('runConfigCatalogSyncError', '智能表同步失败（继续使用本地版本）：{error}', { error: String(info.error || '').trim() })
          : tt('runConfigCatalogLocal', '智能水平表：使用本地内置版本');
        return;
      }
      const sourceName = info.source === 'github' ? 'GitHub' : info.source === 'cache' ? '本地缓存' : '内置快照';
      const rulesInfo = info.taskEvalRules;
      const rulesPart = rulesInfo && rulesInfo.revision
        ? ` · 多语言规则 rev.${rulesInfo.revision}（${(rulesInfo.languages || []).length} 语种）` : '';
      const auxInfo = info.auxStatus;
      const auxPart = auxInfo
        ? (auxInfo.configured
          ? (auxInfo.model ? tt('runConfigAssistantModel', ' · AI 助手模型：{model}', { model: auxInfo.model })
            : tt('runConfigAssistantReady', ' · AI 助手模型已配置'))
          : tt('runConfigAssistantMissing', ' · AI 助手模型未配置'))
        : '';
      catalogStatus.textContent = tt('runConfigCatalogReady', '智能水平表 rev.{rev} · {count} 个模型 · {source}{rules}{aux}', {
        rev: info.revision || 1, count: info.modelCount || 0, source: sourceName, rules: rulesPart, aux: auxPart,
      });
    }
    function loadCatalogMeta() {
      if (catalogMetaLoaded) return;
      catalogMetaLoaded = true;
      request('/api/intelligence-catalog', undefined, 'GET').then(
        info => { if (!isAlive || isAlive()) renderCatalogStatus(info); },
        () => { if (!isAlive || isAlive()) renderCatalogStatus(null); },
      );
    }
    catalogSyncBtn.onclick = () => {
      catalogSyncBtn.disabled = true;
      catalogStatus.textContent = tt('runConfigCatalogSyncing', '正在从 GitHub 同步智能水平表…');
      request('/api/intelligence-catalog/refresh', {}, 'POST').then(
        info => { if (!isAlive || isAlive()) { catalogSyncBtn.disabled = false; renderCatalogStatus(info); } },
        cause => { if (!isAlive || isAlive()) { catalogSyncBtn.disabled = false; renderCatalogStatus({ ok: false, error: cause?.message || String(cause) }); } },
      );
    };

    const DEFAULT_REEVAL_MS = 24 * 60 * 60 * 1000;
    let lastEvaluator = 'aux';
    let lastReevalMs = DEFAULT_REEVAL_MS;
    function syncPresetChips(text) {
      for (const { chip, prompt } of presetEntries) {
        const active = smartRuleHasPreset(text, prompt);
        chip.classList.toggle('is-active', active);
        chip.setAttribute('aria-pressed', String(active));
      }
    }
    function syncAdvancedBadge(text) {
      const customized = lastEvaluator !== 'aux'
        || Boolean(String(text || '').trim())
        || (Number.isFinite(Number(lastReevalMs)) && Number(lastReevalMs) !== DEFAULT_REEVAL_MS);
      advancedBadge.textContent = customized
        ? tt('airGlobalSmartAdvancedCustomized', '已自定义')
        : tt('airGlobalSmartAdvancedHint', '默认已配好，按需展开');
      advancedBadge.classList.toggle('is-custom', customized);
    }

    prefQuality.onclick = () => onPreference?.('quality');
    prefBalanced.onclick = () => onPreference?.('balanced');
    prefSaver.onclick = () => onPreference?.('quota_saver');
    evalSelect.onchange = () => onEvaluator?.(evalSelect.value);
    rulesInput.oninput = () => {
      syncPresetChips(rulesInput.value);
      syncAdvancedBadge(rulesInput.value);
      onCustomRules?.(rulesInput.value);
    };
    for (const { chip, prompt } of presetEntries) {
      chip.onclick = () => {
        const next = toggleSmartRulePreset(rulesInput.value, prompt, rulesInput.maxLength || 1000);
        rulesInput.value = next;
        syncPresetChips(next);
        syncAdvancedBadge(next);
        onCustomRules?.(next);
      };
    }
    reevalSelect.onchange = () => onReeval?.(Math.max(0, Number(reevalSelect.value) || 0));
    modeExclude.onclick = () => onPoolMode?.('exclude');
    modeInclude.onclick = () => onPoolMode?.('include');

    const evalHints = {
      aux: tt('runConfigSmartEvalAssistantHint', '会把可用线路的模型智能表、effort 表与额度传给「设置 → AI 助手」里的模型，由 AI 直接选型；未配置或失败时自动回退本地规则。'),
      jev: tt('runConfigSmartEvalJevHint', '通过你配置的网关调用 JEV。连接失败时，自动改用本地规则。'),
      local: tt('runConfigSmartEvalLocalHint', '在本机按规则与智能水平表选型，无需调用外部模型。'),
    };

    return {
      smartBox, advancedFold, advancedBody, reevalRow, poolModeBar,
      sync({ visible, preference, evaluator, reevalIntervalMs, poolMode, customRules = '' }) {
        lastEvaluator = evaluator;
        lastReevalMs = reevalIntervalMs;
        show(smartBox, visible);
        show(poolModeBar, visible);
        if (visible) loadCatalogMeta();
        prefQuality.setAttribute('aria-checked', String(preference === 'quality'));
        prefBalanced.setAttribute('aria-checked', String(preference === 'balanced'));
        prefSaver.setAttribute('aria-checked', String(preference === 'quota_saver'));
        evalSelect.value = evaluator;
        if (rulesInput.value !== customRules) rulesInput.value = customRules;
        show(presetRow, evaluator !== 'local');
        show(rulesBox, evaluator !== 'local');
        const reevalValue = String(reevalIntervalMs);
        if (![...reevalSelect.options].some(opt => opt.value === reevalValue)) {
          reevalSelect.append(option(doc, reevalValue, `${Math.round(reevalIntervalMs / 3600000)} 小时后重评`));
        }
        reevalSelect.value = reevalValue;
        evalHint.textContent = evalHints[evaluator] || evalHints.aux;
        syncPresetChips(customRules);
        syncAdvancedBadge(customRules);
        if (evaluator === 'jev') advancedFold.open = true;
        modeExclude.setAttribute('aria-checked', String(poolMode === 'exclude'));
        modeInclude.setAttribute('aria-checked', String(poolMode !== 'exclude'));
        modeExclude.classList.toggle('on', poolMode === 'exclude');
        modeInclude.classList.toggle('on', poolMode !== 'exclude');
      },
    };
  }

  function collectPrimarySmartLines({ availableClis, nativePickerItems, vendorNativeSet, vendorNativeProvidersFor, providersOf, cliChoiceLabel }) {
    const out = [];
    const seen = new Set();
    for (const entry of availableClis) {
      if (!entry || !entry.ok) continue;
      const cli = entry.cli;
      if (BORROWED_ONLY_CLIS.has(cli)) continue;
      if (cli === 'opencode') {
        for (const item of nativePickerItems()) {
          const key = `${item.cli}:${item.providerId}`;
          if (seen.has(key)) continue;
          seen.add(key);
          out.push({ key, cli: item.cli, cliLabel: cliChoiceLabel(item.cli), providerId: item.providerId, label: item.label, model: '', provider: null });
        }
        continue;
      }
      if (vendorNativeSet.has(cli)) {
        const natives = vendorNativeProvidersFor ? vendorNativeProvidersFor(cli) : [];
        for (const item of natives) {
          const key = `${cli}:${item.value}`;
          if (seen.has(key)) continue;
          seen.add(key);
          out.push({ key, cli, cliLabel: cliChoiceLabel(cli), providerId: item.value, label: item.label, model: '', provider: null });
        }
        continue;
      }
      for (const provider of providersOf(cli)) {
        if (!isOriginalProviderForCli(provider, cli)) continue;
        const pid = String(provider.id);
        const key = `${cli}:${pid}`;
        if (seen.has(key)) continue;
        seen.add(key);
        out.push({ key, cli, cliLabel: cliChoiceLabel(cli), providerId: pid, label: provider.name || pid, model: provider.model || '', provider });
      }
    }
    return out;
  }

  function createModelCatalogSync({
    scope, aiApi, catalogs, modelSelect, modelStatus,
    getState, providerById, providerless, currentModelValue, fillModel, setModelValue, setProviders, renderFooter,
  }) {
    let modelWatchKey = '';
    let stopModelWatch = null;
    let modelCatalogStatus = null;

    function paintModelStatus() {
      const status = modelCatalogStatus;
      const code = status && status.diagnostic && status.diagnostic.code;
      modelStatus.textContent = !modelWatchKey ? '' : !status || status.refreshing
        ? (modelSelect.options.length > 2 ? '正在后台更新模型…' : '正在加载模型…')
        : code && code !== 'ok' && code !== 'none' && code !== 'ready'
          ? (status.diagnostic.message || '模型列表获取失败，请重新打开后重试。')
          : status.models.length ? '' : '当前账号没有可用模型。';
      modelStatus.hidden = !modelStatus.textContent;
    }

    function stop() {
      if (stopModelWatch) stopModelWatch();
      stopModelWatch = null;
      modelWatchKey = '';
      modelCatalogStatus = null;
    }

    function watchSelected() {
      const { closed, open, currentCli, providerValue } = getState();
      const provider = providerById(currentCli, providerValue);
      const official = /^(codex)-official(?:-[a-f0-9]{16})?$/.test(providerValue)
        || !!(provider && (provider.builtinOfficial || provider.isOfficial) && provider.appType === 'codex');
      const key = !closed && (currentCli === 'codex' || currentCli === 'codex-exp') && official
        ? `${currentCli}:${providerValue}` : '';
      if (key !== modelWatchKey) {
        stop();
        modelWatchKey = key;
        const api = scope();
        if (key && api && typeof api.watchCodexModels === 'function') {
          const selectedProvider = providerValue;
          const selectedCli = currentCli;
          stopModelWatch = api.watchCodexModels({ providerId: selectedProvider }, catalog => {
            const st = getState();
            if (st.closed || !st.open || modelWatchKey !== key) return;
            modelCatalogStatus = catalog;
            for (const [cli, existing] of catalogs) {
              if (cli !== 'codex' && cli !== 'codex-exp') continue;
              const list = existing.providers.map(item => item.id === selectedProvider
                ? { ...item, modelOptions: catalog.diagnostic.code === 'request_failed' && !catalog.models.length
                    ? item.modelOptions : catalog.models.map(model => model.model),
                    model: (catalog.models.find(model => model.isDefault) || {}).model || item.model }
                : item);
              catalogs.set(cli, { ...existing, providers: list });
            }
            if (st.currentCli !== selectedCli || st.providerValue !== selectedProvider) return;
            const selected = currentModelValue();
            fillModel(selectedProvider, selectedCli, selected);
            setModelValue(currentModelValue());
            paintModelStatus();
            renderFooter();
          });
        }
      }
      paintModelStatus();
    }

    function warmRelay() {
      const { closed, open, epoch, currentCli, providerValue } = getState();
      if (closed || providerless(currentCli) || !providerValue) return;
      const provider = providerById(currentCli, providerValue);
      if (!provider || provider.builtinSource || provider.virtual || provider.isOfficial || !provider.baseUrl) return;
      if (provider.aliasMap && Object.keys(provider.aliasMap).length) return;
      if (typeof aiApi.warmProviderModels !== 'function') return;
      const marker = epoch;
      const selectedCli = currentCli;
      const selectedProvider = providerValue;
      void aiApi.warmProviderModels(selectedProvider, () => {
        const st = getState();
        if (st.closed || !st.open || marker !== st.epoch || st.currentCli !== selectedCli || st.providerValue !== selectedProvider) return;
        const selected = currentModelValue();
        fillModel(selectedProvider, selectedCli, selected);
        setModelValue(currentModelValue());
        renderFooter();
      });
    }

    return { stop, watchSelected, warmRelay, paintModelStatus };
  }

  const OFFICIAL_GLOBAL_SMART_PRESET_ID = 'official:global-smart';
  const OFFICIAL_DEFAULT_REEVAL_MS = 24 * 60 * 60 * 1000;

  function isOfficialPreset(item) {
    if (!item || typeof item !== 'object') return false;
    return item.official === true || String(item.id || '').trim() === OFFICIAL_GLOBAL_SMART_PRESET_ID;
  }

  // The only keys a user may override on the built-in official preset; mirrors
  // `OFFICIAL_OVERRIDE_KEYS` in native/core/src/run_config_presets.rs. Its
  // identity and shape always come from the built-in base, so changing the base
  // still reaches machines that already saved an override.
  const OFFICIAL_OVERRIDE_KEYS = Object.freeze([
    'customRules', 'excludedProviders', 'smartPreference', 'evaluator',
    'jevGateway', 'jevEndpoint', 'jevModel', 'jevApiKeyName',
    'allowAutoEffort', 'preferMaxQuota', 'reevalIntervalMs', 'sticky', 'savedAt',
  ]);
  const JEV_OVERRIDE_KEYS = Object.freeze(new Set(['jevGateway', 'jevEndpoint', 'jevModel', 'jevApiKeyName']));

  function jevFieldsFromRouting(evaluator, routing) {
    if (evaluator !== 'jev' || !routing || typeof routing !== 'object') return {};
    const gw = String(routing.gateway || '').trim().toLowerCase();
    const out = {};
    if (['vercel', 'openrouter', 'typesafe', 'custom'].includes(gw)) out.jevGateway = gw;
    const ep = String(routing.endpoint || '').trim();
    if (out.jevGateway === 'custom' && ep) out.jevEndpoint = ep;
    const model = String(routing.model || '').trim();
    if (model) out.jevModel = model;
    const keyName = String(routing.apiKeyName || '').trim();
    if (keyName) out.jevApiKeyName = keyName;
    return out;
  }

  function routingFromPresetJev(preset) {
    if (!preset || typeof preset !== 'object') return null;
    const gateway = String(preset.jevGateway || '').trim().toLowerCase();
    const endpoint = String(preset.jevEndpoint || '').trim();
    const model = String(preset.jevModel || '').trim();
    const apiKeyName = String(preset.jevApiKeyName || '').trim();
    if (!gateway && !endpoint && !model && !apiKeyName) return null;
    return {
      ...(gateway ? { gateway } : {}),
      ...(endpoint ? { endpoint } : {}),
      ...(model ? { model } : {}),
      ...(apiKeyName ? { apiKeyName } : {}),
    };
  }

  function officialPresetBase(tt) {
    const label = typeof tt === 'function'
      ? tt('runConfigOfficialGlobalSmart', '全局智能')
      : '全局智能';
    return {
      id: OFFICIAL_GLOBAL_SMART_PRESET_ID,
      name: label,
      official: true,
      protocol: 'anthropic',
      pick: 'smart',
      tiering: 'intelligence',
      smartPreference: 'balanced',
      evaluator: 'aux',
      poolMode: 'exclude',
      excludedProviders: [],
      allowAutoEffort: true,
      preferMaxQuota: true,
      reevalIntervalMs: OFFICIAL_DEFAULT_REEVAL_MS,
      maxAttempts: 2,
      sticky: true,
      recent: false,
      savedAt: 0,
      candidates: [],
    };
  }

  // What the user actually edited, measured against the built-in base. Returns
  // null when nothing differs, so an untouched official preset is never stored.
  function officialOverrideOf(entry, tt) {
    if (!entry || typeof entry !== 'object') return null;
    const base = officialPresetBase(tt);
    // 「没设过」和「设成空」是一回事：空串/空数组不算覆盖，否则清空规则会留下一条
    // 等价于默认值的覆盖层。
    const blank = value => value === undefined || value === null
      || (typeof value === 'string' && value.trim() === '')
      || (Array.isArray(value) && value.length === 0);
    const out = {};
    let touched = false;
    const keepJev = String(entry.evaluator || '').trim() === 'jev';
    for (const key of OFFICIAL_OVERRIDE_KEYS) {
      if (JEV_OVERRIDE_KEYS.has(key) && !keepJev) continue;
      if (entry[key] === undefined) continue;
      if (blank(entry[key]) && blank(base[key])) continue;
      if (JSON.stringify(entry[key]) === JSON.stringify(base[key])) continue;
      out[key] = entry[key];
      if (key !== 'savedAt') touched = true;
    }
    // savedAt alone is not an override: it only timestamps the other fields.
    return touched ? out : null;
  }

  function officialPresets(tt, override) {
    const preset = officialPresetBase(tt);
    if (override && typeof override === 'object') {
      for (const key of OFFICIAL_OVERRIDE_KEYS) {
        if (override[key] !== undefined) preset[key] = override[key];
      }
    }
    return [Object.freeze(preset)];
  }

  // 官方预设「全局智能」存不进用户预设表（那份只放用户预设），用户对它的改动
  // 单独缓存在这个键下；服务端 run-config-presets.json 的 officialOverride 才权威。
  const OFFICIAL_OVERRIDE_KEY = 'multicc.autoProvider.officialOverride.v1';

  function createOfficialOverrideStore({ storage, tt }) {
    const read = () => {
      try {
        const store = storage();
        if (!store) return null;
        const raw = JSON.parse(store.getItem(OFFICIAL_OVERRIDE_KEY) || 'null');
        return raw && typeof raw === 'object' && !Array.isArray(raw) ? raw : null;
      } catch (_) { return null; }
    };
    const write = (value) => {
      try {
        const store = storage();
        if (!store) return false;
        if (value) store.setItem(OFFICIAL_OVERRIDE_KEY, JSON.stringify(value));
        else store.removeItem(OFFICIAL_OVERRIDE_KEY);
        return true;
      } catch (_) { return false; }
    };
    // 发给服务端的预设表：用户预设 + 官方条目。官方条目只有在本机确实改过时才带
    // 上 —— 服务端把「body 里没有官方条目」理解为「别动已存的覆盖层」，这样旧客
    // 户端（以及还不认识这个键的 App）整表 PUT 时不会抹掉用户的全局规则。
    const payload = (userPresets) => {
      const override = read();
      const list = Array.isArray(userPresets) ? userPresets : [];
      return override ? [{ ...officialPresets(tt, override)[0] }, ...list] : list;
    };
    // 把草稿里属于官方预设的那几项折成覆盖层。全部回到内置默认时给一条只有
    // savedAt 的条目 —— 服务端据此清空覆盖层（「没有官方条目」另有含义：别动）。
    const draftOverride = (draft) => {
      const savedAt = Date.now();
      return officialOverrideOf({ ...officialPresets(tt)[0], ...draft, savedAt }, tt) || { savedAt };
    };
    return { read, write, payload, draftOverride };
  }

  function mergeWithOfficialPresets(list, tt, override) {
    const builtins = officialPresets(tt, override);
    const ids = new Set(builtins.map(item => item.id));
    const user = (Array.isArray(list) ? list : [])
      .filter(item => item && !isOfficialPreset(item) && !ids.has(String(item.id || '').trim()));
    return [...builtins, ...user];
  }

  // 「这份池子出自哪份预设」的判定与出处。纯函数，run-config.js 只做转发。
  function createPresetMatcher({ clean }) {
    const rows = list => poolRows(list, clean);
    // 认出一份预设：presetId 最可靠（预设后来改名或加减线路也还指着它）；老记录
    // 退回池子指纹；再退一步，池子是某份预设删过线路后的样子 —— 只有唯一命中才算，
    // 两份预设都包含它就宁可不说名字。
    function matchPreset(selection, presets) {
      const named = (Array.isArray(presets) ? presets : [])
        .filter(item => item && !item.recent && clean(item.name) && Array.isArray(item.candidates));
      if (!named.length) return null;
      const presetId = clean(selection && selection.presetId);
      if (presetId) {
        const byId = named.find(item => clean(item.id) === presetId);
        if (byId) return byId;
      }
      const pool = rows(selection && selection.candidates);
      if (!pool.length) return null;
      const exact = named.find(item => samePool(rows(item.candidates), pool));
      if (exact) return exact;
      const contains = named.filter(item => poolIsSubset(pool, rows(item.candidates)));
      return contains.length === 1 ? contains[0] : null;
    }
    // 保存时把出处写进 providerSelection：用户明确套用过的优先，否则由 matchPreset
    // 按池子认；都不中就不写，免得给手搭的池子凭空安一个名字。
    function presetProvenance(selection, presets, activeId) {
      const list = Array.isArray(presets) ? presets : [];
      const applied = list.find(item => item && !item.recent && clean(item.name) && clean(item.id) === clean(activeId));
      if (applied) return clean(applied.id);
      const hit = matchPreset(selection, list);
      return hit ? clean(hit.id) : '';
    }
    return { matchPreset, presetProvenance };
  }

  // 首次引导只记「看过了」这一个事实；存储被禁（Safari 私密窗口等）时读不到
  // 就当作没看过，写失败也不抛 —— 引导只是提示，不能拦住对话框。
  function createGuideFlags(key) {
    const seen = (storage) => {
      try {
        if (!storage || typeof storage.getItem !== 'function') return false;
        return !!storage.getItem(key);
      } catch (_) { return false; }
    };
    const mark = (storage) => {
      try {
        if (!storage || typeof storage.setItem !== 'function') return false;
        storage.setItem(key, '1');
        return true;
      } catch (_) { return false; }
    };
    return { seen, mark };
  }

  function routeLabel(pickLabel, count, presetName) {
    return `⚡ 自动 · ${presetName ? `${presetName} · ` : ''}${pickLabel} · ${count} 条`;
  }

  // 把 pillModel 的结果拼成一行文字（含「本轮 …」那段）。
  function pillText(model) {
    if (!model) return '';
    const head = model.tone === 'auto'
      ? [model.text, model.turn ? `本轮 ${model.turn}` : ''].filter(Boolean).join(' ｜')
      : model.text;
    return head;
  }

  function renderPresetBar({ doc, el, option, show, tt, presets, activePresetId, presetSelect, presetDelete, presetChips, missingCount, missingSuffix, onApply, onDelete }) {
    const labelOf = item => {
      const base = item.name || tt('runConfigPresetRecent', '最近用过');
      if (isOfficialPreset(item)) {
        return tt('runConfigPresetOfficialOption', '{name}（官方）', { name: base });
      }
      return base + missingSuffix(missingCount(item));
    };
    presetSelect.replaceChildren(option(doc, '', presets.length
      ? tt('autoEditorPresetPlaceholder', '套用预设…') : tt('autoEditorPresetEmpty', '还没有预设')),
    ...presets.map(item => option(doc, item.id, labelOf(item))));
    const active = presets.find(item => item.id === activePresetId) || null;
    const resolvedActiveId = active ? active.id : '';
    presetSelect.value = resolvedActiveId;
    presetSelect.disabled = !presets.length;
    show(presetDelete, !!active && !isOfficialPreset(active));
    presetChips.replaceChildren(...presets.map(item => {
      const official = isOfficialPreset(item);
      const chip = el(doc, 'span', `rc-preset-chip${official ? ' is-official' : ''}${item.id === resolvedActiveId ? ' is-active' : ''}`);
      const label = item.name || tt('runConfigPresetRecent', '最近用过');
      const gone = official ? 0 : missingCount(item);
      const trigger = el(doc, 'button', 'rc-preset-chip-apply');
      trigger.type = 'button';
      if (official) trigger.append(el(doc, 'span', 'rc-preset-badge', tt('runConfigPresetOfficialBadge', '官方')));
      const text = el(doc, 'span', null, label + missingSuffix(gone));
      if (gone > 0) {
        text.classList.add('is-missing');
        text.title = tt('runConfigPresetMissingHint', '这份预设里有线路的供应商已被删除；套用时会跳过这些线路，只套用其余有效线路。');
      }
      trigger.append(text);
      trigger.onclick = () => onApply(item.id);
      chip.append(trigger);
      if (!official) {
        const remove = el(doc, 'button', 'rc-preset-chip-x', '✕');
        remove.type = 'button';
        remove.title = remove.ariaLabel = `${tt('autoEditorPresetDelete', '删除预设')}：${label}`;
        remove.onclick = () => onDelete(item.id);
        chip.append(remove);
      }
      return chip;
    }));
    show(presetChips, presets.length > 0);
    return resolvedActiveId;
  }

  function createSubagentSection(opts) {
    const {
      doc, el, option, show, tt, scope, request, aiApi, catalogApi,
      draft, terminalDraft, config, getCurrentCli, isAutoMode, getEffectiveAutoRows,
      getPrimaryProviderId, providersOf, allProviders, catalogs, catalogErrors, loadCatalog,
      modelState, limitSuffix, cliLabel, manageButton, isClosed,
      clean, subagentFamily, subagentFamilyLabel, subagentFamilyCli,
      normalizeSubagentRoute, sameSubagentRoute, syncSummary, clearSummary,
      guideSeen, markGuideSeen,
    } = opts;

    let subagentSeed = config.subagent && typeof config.subagent === 'object' ? config.subagent : null;
    let subDefaults = { claude: null, codex: null };
    let subDefaultsSynced = false;
    let subFamilyCatalogPending = false;
    let subagentTouched = false;
    let subagentSeedAuto = !!(subagentSeed && (subagentSeed.inherited === true || config.subagentInherited === true));
    let subagentSeedFamily = subagentSeed ? subagentFamily(config.cli || getCurrentCli()) : '';
    let cliSwitched = false;
    let subGuideSeenOnOpen = guideSeen(scope() && scope().localStorage);
    let subGuideShown = false;
    let subGuideDismissed = false;
    let subPreview = null;
    let subPreviewSeq = 0;
    let subPreviewTimer = null;
    let subPreviewKey = '';
    let savedPending = false;
    let subSyncUnavailable = false;
    let subClearPlan = null;
    let subClearBusy = false;
    let subNotice = null;

    const subSection = el(doc, 'section', 'air-config-section rc-sub');
    const subHead = el(doc, 'div', 'air-config-section-head rc-sub-head');
    const subHeading = el(doc, 'div', 'rc-sub-heading');
    const subTitleRow = el(doc, 'div', 'rc-sub-title-row');
    const subNewBadge = el(doc, 'span', 'rc-sub-new', tt('runConfigGuideNew', 'NEW'));
    show(subNewBadge, false);
    const subState = el(doc, 'span', 'rc-sub-state');
    subTitleRow.append(el(doc, 'h3', null, tt('runConfigSubTitle', '子 agent')), subNewBadge, subState);
    subHeading.append(subTitleRow, el(doc, 'p', 'rc-sub-subtitle', tt('runConfigSubSubtitle', '子 agent 派出去的子任务用哪条线路和模型')));
    subHead.append(subHeading);
    const subWhy = el(doc, 'p', 'rc-sub-why', tt('runConfigSubWhy', '主任务用强模型，子 agent 换更便宜或更快的线路，主任务不受影响，能省不少额度'));
    const subGuide = el(doc, 'div', 'rc-sub-guide');
    subGuide.append(
      el(doc, 'h4', null, tt('runConfigGuideTitle', '新功能：子 agent 可以单独选线路和模型')),
      el(doc, 'p', null, tt('runConfigGuideBody', 'CLI 派出去的子任务默认跟主线路走；换一条更便宜或更快的线路，主任务不受影响，能省额度；下面勾选「同步」可以一键套用到所有没单独设置的同 CLI 任务，以后新建的也默认这样')),
    );
    const subGuideActions = el(doc, 'div', 'rc-sub-guide-actions');
    const subGuideApply = el(doc, 'button', 'rc-sub-guide-apply primary', tt('runConfigGuideApply', '现在设置'));
    const subGuideDismiss = el(doc, 'button', 'rc-sub-guide-dismiss', tt('runConfigGuideDismiss', '知道了'));
    subGuideApply.type = subGuideDismiss.type = 'button';
    subGuideActions.append(subGuideApply, subGuideDismiss);
    subGuide.append(subGuideActions);
    show(subGuide, false);
    const subRow = el(doc, 'div', 'rc-two');
    const subProviderField = el(doc, 'label', 'rc-field');
    subProviderField.append(el(doc, 'span', null, tt('runConfigSubProvider', '子 agent 线路')));
    const subProviderSelect = el(doc, 'select', 'rc-sub-provider');
    subProviderSelect.setAttribute('aria-label', tt('runConfigSubProvider', '子 agent 线路'));
    subProviderField.append(subProviderSelect, manageButton());
    const subModelField = el(doc, 'label', 'rc-field');
    subModelField.append(el(doc, 'span', null, tt('runConfigSubModel', '子 agent 模型')));
    const subModelSelect = el(doc, 'select', 'rc-sub-model');
    subModelSelect.setAttribute('aria-label', tt('runConfigSubModel', '子 agent 模型'));
    const subModelCustom = el(doc, 'input', 'rc-sub-model-custom');
    subModelCustom.maxLength = 100;
    subModelField.append(subModelSelect, subModelCustom);
    subRow.append(subProviderField, subModelField);
    const subHint = el(doc, 'p', 'rc-note rc-sub-hint', tt('runConfigSubHint', '选「随主（默认）」就是子 agent 和主线路用同一条线路、同一个模型。'));
    const subSyncLabel = el(doc, 'label', 'rc-check rc-sub-sync');
    const subSyncBox = el(doc, 'input');
    subSyncBox.type = 'checkbox';
    const subSyncText = el(doc, 'span', null, tt('runConfigSyncLabel', '同步给所有没单独设置子 agent 的 {cli} 任务，之后新建的也默认用这套', { cli: '' }));
    subSyncLabel.append(subSyncBox, subSyncText);
    const subSyncStatus = el(doc, 'p', 'rc-sub-sync-status');
    subSyncStatus.setAttribute('role', 'status');
    const subGlobal = el(doc, 'div', 'rc-sub-global-list');
    const subGlobalRows = {};
    for (const family of ['claude', 'codex']) {
      const row = el(doc, 'div', 'rc-sub-global');
      row.dataset.family = family;
      const label = el(doc, 'span', 'rc-sub-global-text');
      const clear = el(doc, 'button', 'rc-sub-clear', tt('runConfigClearGlobal', '清除'));
      const confirm = el(doc, 'button', 'rc-sub-clear-confirm', tt('runConfigClearConfirm', '确认清除'));
      const cancel = el(doc, 'button', 'rc-sub-clear-cancel', tt('runConfigCancel', '取消'));
      clear.type = confirm.type = cancel.type = 'button';
      row.append(label, clear, confirm, cancel);
      subGlobal.append(row);
      subGlobalRows[family] = { row, text: label, clear, confirm, cancel };
    }
    subSection.append(subHead, subWhy, subGuide, subRow, subHint, subSyncLabel, subSyncStatus, subGlobal);

    function subCli() {
      if (isAutoMode()) {
        const list = getEffectiveAutoRows();
        return list.length ? clean(list[0].cli) : '';
      }
      return getCurrentCli();
    }

    function fillSubModel(select, custom, cli, providerId, preferred) {
      const state = modelState(cli);
      const choices = [...new Set(aiApi.buildModelChoices(providerId, state))].filter(c => c && c !== '__custom__');
      const wanted = aiApi.normalizeModel(providerId, preferred || '', state);
      const items = [option(doc, '', tt('runConfigNotSet', '不设置'))];
      for (const choice of choices) items.push(option(doc, choice, aiApi.modelChoiceLabel(choice, providerId, state)));
      items.push(option(doc, '__custom__', tt('runConfigModelCustom', '自定义…')));
      syncOptions(select, items);
      const known = !!wanted && choices.includes(wanted);
      select.value = known ? wanted : (wanted ? '__custom__' : '');
      custom.value = known ? '' : (wanted || '');
      show(custom, select.value === '__custom__');
    }

    function absorbDefaults(catalog) {
      if (subDefaultsSynced) return;
      const routes = catalog && catalog.defaults && catalog.defaults.subagent;
      if (!routes || typeof routes !== 'object') return;
      subDefaults = { claude: normalizeSubagentRoute(routes.claude), codex: normalizeSubagentRoute(routes.codex) };
    }

    function applySyncedDefaults(value) {
      const source = value && typeof value === 'object' ? value : {};
      const routes = source.subagent && typeof source.subagent === 'object' ? source.subagent : source;
      subDefaults = { claude: normalizeSubagentRoute(routes.claude), codex: normalizeSubagentRoute(routes.codex) };
      subDefaultsSynced = true;
    }

    function findProviderAnywhere(id) {
      const wanted = clean(id);
      return wanted ? (allProviders().find(item => String(item.id) === wanted) || null) : null;
    }

    function ensureFamilyCatalog(family) {
      const cli = subagentFamilyCli(family);
      if (!cli || catalogs.has(cli) || catalogErrors.has(cli) || subFamilyCatalogPending) return;
      subFamilyCatalogPending = true;
      loadCatalog(cli).then(() => { subFamilyCatalogPending = false; if (!isClosed()) paintSubMeta(); },
        () => { subFamilyCatalogPending = false; });
    }

    function reduceMotion() {
      try {
        const api = scope();
        return !!(api && typeof api.matchMedia === 'function' && api.matchMedia('(prefers-reduced-motion: reduce)').matches);
      } catch (_) { return false; }
    }

    function maybeShowSubGuide() {
      if (terminalDraft || subGuideShown || subGuideDismissed || subGuideSeenOnOpen) return;
      subGuideShown = true;
      show(subGuide, true); show(subNewBadge, true);
      subSection.classList.add('is-guide');
      const smooth = !reduceMotion();
      const scroll = () => {
        if (isClosed() || subGuideDismissed) return;
        try { subSection.scrollIntoView({ behavior: smooth ? 'smooth' : 'auto', block: 'center' }); } catch (_) {}
      };
      const raf = scope() && scope().requestAnimationFrame;
      if (typeof raf === 'function') raf(() => raf(scroll));
      else setTimeout(scroll, 0);
    }

    function dismissSubGuide() {
      if (!subGuideShown || subGuideDismissed) return;
      subGuideDismissed = true; subGuideSeenOnOpen = true;
      show(subGuide, false); show(subNewBadge, false);
      subSection.classList.remove('is-guide');
      markGuideSeen(scope() && scope().localStorage);
    }

    function markSubagentTouched() {
      subagentTouched = true; subagentSeedAuto = false; subagentSeedFamily = subagentFamily(subCli());
    }

    function collect() {
      const cli = subCli();
      if (terminalDraft || !cli || !aiApi.supportsSubagentCli(cli)) return null;
      const model = subModelSelect.value === '__custom__' ? subModelCustom.value.trim() : subModelSelect.value;
      return aiApi.resolveSubagent({ cli, providerId: subProviderSelect.value, primaryProviderId: getPrimaryProviderId(), model });
    }

    function followsGlobal(route = collect()) {
      return !!route && subagentSeedAuto && !subagentTouched && sameSubagentRoute(route, subagentSeed);
    }

    function seedDraft() {
      if ((!draft && !cliSwitched) || terminalDraft || subagentTouched) return false;
      const cli = subCli(), family = subagentFamily(cli);
      if (!family || !catalogs.get(cli)) return false;
      if (subagentSeedFamily === family && subagentSeed && !subagentSeedAuto) return false;
      const def = subDefaults[family] || null;
      subagentSeedFamily = family;
      if (sameSubagentRoute(def, subagentSeed)) { subagentSeedAuto = !!def; return false; }
      subagentSeed = def; subagentSeedAuto = !!def;
      return true;
    }

    function applyPresetSubagent(presetSubagent) {
      if (presetSubagent) {
        subagentSeed = presetSubagent; subagentTouched = true; subagentSeedAuto = false;
      } else if (!subagentSeed) {
        const family = subagentFamily(subCli());
        subagentSeed = (family && subDefaults[family]) || null;
        subagentSeedAuto = !!subagentSeed;
      }
      subagentSeedFamily = subagentFamily(subCli());
    }

    function resetSyncPreview() {
      subSyncBox.checked = false; ++subPreviewSeq;
      if (subPreviewTimer) { clearTimeout(subPreviewTimer); subPreviewTimer = null; }
      subPreviewKey = ''; subPreview = null;
    }

    function paintSyncStatus() {
      const summary = subSyncUnavailable ? syncSummary({ state: 'unavailable' })
        : subSyncBox.checked && subPreview ? syncSummary(subPreview) : subNotice;
      subSyncStatus.textContent = summary ? summary.text : '';
      subSyncStatus.classList.toggle('is-ready', !!summary && summary.tone === 'ready');
      subSyncStatus.classList.toggle('is-error', !!summary && summary.tone === 'error');
    }

    function paintGlobal() {
      for (const lane of ['claude', 'codex']) {
        const refs = subGlobalRows[lane];
        if (!refs) continue;
        const route = subDefaults[lane];
        const provider = route && findProviderAnywhere(route.providerId);
        if (route && !provider) ensureFamilyCatalog(lane);
        const confirming = !!subClearPlan && subClearPlan.family === lane;
        refs.row.classList.toggle('is-confirm', confirming);
        show(refs.clear, !confirming && !!route);
        show(refs.confirm, confirming); show(refs.cancel, confirming);
        refs.clear.disabled = subClearBusy || subSyncUnavailable;
        refs.confirm.disabled = refs.cancel.disabled = subClearBusy;
        const familyName = subagentFamilyLabel(lane);
        refs.text.textContent = confirming ? clearSummary(subClearPlan)
          : !route ? tt('runConfigGlobalFamilyNone', '{family}：未设置（新任务随主线路）', { family: familyName })
            : provider ? tt('runConfigGlobalFamilyRoute', '{family}：{line} · {model}', { family: familyName, line: provider.name || provider.id, model: route.model })
              : tt('runConfigGlobalFamilyMissing', '{family}：{id} · {model}（线路已不可用）', { family: familyName, id: route.providerId, model: route.model });
      }
    }

    function queueSyncPreview() {
      if (!subSyncBox.checked || subSyncBox.disabled || isClosed() || terminalDraft) return;
      const cli = subCli();
      if (!cli || !aiApi.supportsSubagentCli(cli)) return;
      const key = JSON.stringify([cli, collect()]);
      if (key === subPreviewKey) return;
      ++subPreviewSeq;
      if (subPreviewTimer) clearTimeout(subPreviewTimer);
      subPreviewTimer = setTimeout(() => {
        subPreviewTimer = null;
        if (isClosed() || key === subPreviewKey || !subSyncBox.checked || subSyncBox.disabled) return;
        const nowCli = subCli();
        if (!nowCli || !aiApi.supportsSubagentCli(nowCli)) return;
        subPreviewKey = key;
        runSyncPreview(nowCli, key);
      }, 300);
    }

    function noteSubagentFailure(cause) {
      subSyncUnavailable = subSyncUnavailable || !!(cause && cause.status === 503);
      if (subSyncUnavailable) { resetSyncPreview(); subSyncBox.disabled = true; subNotice = null; return; }
      subNotice = { tone: 'error', text: tt('runConfigClearFailed', '清除失败：{error}', { error: (cause && cause.message) || String(cause) }) };
    }

    async function runSyncPreview(cli, key) {
      const seq = ++subPreviewSeq;
      subPreview = { state: 'loading' }; paintSyncStatus();
      try {
        const result = await request('/api/subagent-defaults/sync', { cli, subagent: collect(), dryRun: true });
        if (isClosed() || seq !== subPreviewSeq || key !== subPreviewKey) return;
        if (result && result.defaults) applySyncedDefaults(result.defaults);
        subPreview = { state: 'ready', family: (result && result.family) || subagentFamily(cli), counts: (result && result.counts) || {} };
        paintSyncStatus();
      } catch (cause) {
        if (isClosed() || seq !== subPreviewSeq || key !== subPreviewKey) return;
        if (cause && cause.status === 503) noteSubagentFailure(cause);
        else subPreview = { state: 'error', error: (cause && cause.message) || String(cause) };
        paintSyncStatus(); paintGlobal();
      }
    }

    function paintSubMeta() {
      const cli = subCli();
      if (terminalDraft || !cli || !aiApi.supportsSubagentCli(cli)) return;
      const family = subagentFamily(cli), set = collect(), global = followsGlobal(set);
      subState.textContent = !set ? tt('runConfigSubStateFollow', '跟随主线路')
        : global ? tt('runConfigSubStateGlobal', '跟随全局默认') : tt('runConfigSubStateSet', '已单独设置');
      subState.classList.toggle('is-set', !!set && !global);
      subState.classList.toggle('is-global', global);
      subSyncText.textContent = tt('runConfigSyncLabel', '同步给所有没单独设置子 agent 的 {cli} 任务，之后新建的也默认用这套',
        { cli: subagentFamilyLabel(family) || cliLabel(cli) });
      if (!set && subSyncBox.checked) resetSyncPreview();
      subSyncBox.disabled = subSyncUnavailable || !set;
      paintSyncStatus(); paintGlobal(); queueSyncPreview(); maybeShowSubGuide();
    }

    function render(force) {
      const cli = subCli();
      const supported = !!cli && aiApi.supportsSubagentCli(cli) && !terminalDraft;
      show(subSection, supported);
      if (!supported) { delete subProviderSelect.dataset.seedKey; return; }
      const prevProvider = subProviderSelect.value;
      const prevModel = subModelSelect.value === '__custom__' ? subModelCustom.value.trim() : subModelSelect.value;
      const prevCustom = subModelSelect.value === '__custom__';
      const items = [option(doc, '', tt('runConfigSubFollow', '随主（默认）'))];
      for (const provider of providersOf(cli)) {
        if ((cli === 'codex' || cli === 'codex-exp') && provider.isOfficial) continue;
        items.push(option(doc, provider.id, aiApi.providerLabel(provider, false) + limitSuffix(provider)));
      }
      syncOptions(subProviderSelect, items);
      const seed = subagentSeed, wanted = seed ? String(seed.providerId || '') : '';
      const seedKey = [cli, wanted, seed ? (seed.model || '') : ''].join('\u0000');
      if (force || subProviderSelect.dataset.seedKey !== seedKey) {
        subProviderSelect.value = items.some(item => item.value === wanted) ? wanted : '';
        fillSubModel(subModelSelect, subModelCustom, cli, subProviderSelect.value || getPrimaryProviderId(), seed ? seed.model || '' : '');
        subProviderSelect.dataset.seedKey = seedKey;
        paintSubMeta();
        return;
      }
      subProviderSelect.value = items.some(item => item.value === prevProvider) ? prevProvider : '';
      fillSubModel(subModelSelect, subModelCustom, cli, subProviderSelect.value || getPrimaryProviderId(), prevModel);
      if (prevCustom) { subModelSelect.value = '__custom__'; show(subModelCustom, true); }
      paintSubMeta();
    }

    function refreshSubLine() {
      const cli = subCli();
      if (!cli || !aiApi.supportsSubagentCli(cli) || terminalDraft) return;
      const current = subModelSelect.value === '__custom__' ? subModelCustom.value.trim() : subModelSelect.value;
      fillSubModel(subModelSelect, subModelCustom, cli, subProviderSelect.value || getPrimaryProviderId(), current);
      paintSubMeta();
    }

    async function clearGlobal(confirmed, family = subagentFamily(subCli())) {
      if (!family || subClearBusy || subSyncUnavailable || isClosed()) return;
      const cli = subagentFamilyCli(family);
      if (!cli) return;
      subClearBusy = true; subNotice = null; paintGlobal();
      try {
        const result = await request('/api/subagent-defaults/sync', { cli, subagent: null, dryRun: !confirmed });
        if (isClosed()) return;
        const counts = (result && result.counts) || {};
        subClearPlan = confirmed ? null : { family: (result && result.family) || family, counts };
        if (confirmed) {
          if (result && result.defaults) applySyncedDefaults(result.defaults);
          subNotice = { tone: 'ready', text: tt('runConfigClearFamilyDone', '已清除 {family} 家族默认，{n} 个任务恢复随主',
            { family: subagentFamilyLabel(family), n: (Number(counts.applied) || 0) + (Number(counts.deferred) || 0) }) };
          if (family === subagentFamily(subCli()) && followsGlobal()) { subagentSeed = null; subagentSeedAuto = false; render(true); }
        }
      } catch (cause) {
        if (isClosed()) return;
        subClearPlan = null; noteSubagentFailure(cause);
      } finally {
        subClearBusy = false;
        if (!isClosed()) { paintSyncStatus(); paintGlobal(); }
      }
    }

    async function finishSync({ dialog, error, submit }) {
      if (!subSyncBox.checked || subSyncBox.disabled) { dialog.close(); return; }
      const cli = subCli();
      if (!cli || !aiApi.supportsSubagentCli(cli)) { dialog.close(); return; }
      try {
        const result = await request('/api/subagent-defaults/sync', { cli, subagent: collect() });
        if (result && result.defaults) applySyncedDefaults(result.defaults);
        savedPending = false;
        dialog.close();
      } catch (cause) {
        savedPending = true;
        error.textContent = tt('runConfigSyncSaveFailed', '本任务已保存，但同步失败：{error}', { error: (cause && cause.message) || String(cause) });
        submit.textContent = tt('runConfigSyncRetry', '重试同步');
        submit.disabled = false;
        if (cause && cause.status === 503) noteSubagentFailure(cause);
        else subPreview = null;
        paintSyncStatus(); paintGlobal();
      }
    }

    subProviderSelect.onchange = () => { markSubagentTouched(); dismissSubGuide(); refreshSubLine(); };
    subModelSelect.onchange = () => {
      markSubagentTouched(); dismissSubGuide();
      show(subModelCustom, subModelSelect.value === '__custom__');
      if (subModelSelect.value === '__custom__') subModelCustom.focus();
      paintSubMeta();
    };
    subModelCustom.oninput = () => { markSubagentTouched(); paintSubMeta(); };
    subGuideApply.onclick = () => { dismissSubGuide(); subProviderSelect.focus(); };
    subGuideDismiss.onclick = () => dismissSubGuide();
    subSyncBox.onchange = () => {
      subNotice = null;
      if (subSyncBox.checked) { subPreviewKey = ''; subPreview = { state: 'loading' }; paintSyncStatus(); queueSyncPreview(); }
      else { resetSyncPreview(); paintSyncStatus(); }
    };
    for (const family of ['claude', 'codex']) {
      const refs = subGlobalRows[family];
      refs.clear.onclick = () => { clearGlobal(false, family); };
      refs.confirm.onclick = () => { clearGlobal(true, family); };
      refs.cancel.onclick = () => { subClearPlan = null; paintGlobal(); };
    }

    return {
      section: subSection,
      absorbDefaults,
      markCliSwitched: () => { cliSwitched = true; },
      seedDraft,
      applyPresetSubagent,
      render,
      queueSyncPreview,
      collect,
      followsGlobal,
      hasSavedPending: () => savedPending,
      finishSync,
    };
  }

  function createLinePicker(opts) {
    const {
      doc, dialog, el, show, tt, mark, aiApi, catalogApi,
      vendorNativeSet, vendorOnlyClis, vendorNativeProvidersFor,
      availableClis, loadCatalog, catalogErrors,
      getRows, isSmartMode, isNativeLine, cliChoiceLabel, limitBadge, onAddRow, isClosed,
    } = opts;
    let pickerOpen = false, pickerFilter = '', pickerData = null, pickerListHost = null;
    const addButton = el(doc, 'button', 'rc-add', `＋ ${tt('runConfigAddLine', '添加线路')}`);
    addButton.type = 'button';
    const pickerHost = el(doc, 'div', 'rc-picker-host');

    function nativePickerItems() {
      return aiApi.openCodeNativeProviders().map(item => ({
        providerId: item.value, cli: 'opencode', model: '', label: item.label.replace(/^OpenCode 原生 · /, ''),
      }));
    }

    function loadPickerData() {
      const wanted = availableClis().filter(item => item.ok).map(item => item.cli);
      return Promise.all(wanted.map(cli => {
        if (cli === 'opencode') return { cli, native: true, error: false, items: nativePickerItems() };
        const native = vendorNativeSet.has(cli);
        const natives = native ? vendorNativeProvidersFor(cli).map(item => ({ providerId: item.value, cli, model: '', label: item.label })) : [];
        if (vendorOnlyClis.has(cli)) return { cli, native, error: false, items: natives };
        return loadCatalog(cli).then(catalog => ({
          cli, native, error: false,
          items: [...catalogApi.providersForCli(catalog, cli).map(provider => ({
            providerId: String(provider.id), cli, model: provider.model || '', label: provider.name || provider.id, provider,
          })), ...natives],
        }), () => ({ cli, native, error: true, items: natives }));
      }));
    }

    function renderList(changedGroup) {
      const host = pickerListHost;
      if (!host) return;
      const keepScroll = host.scrollTop;
      if (!changedGroup) host.replaceChildren();
      const pooled = new Set(getRows().map(row => `${row.cli}\n${row.providerId}`));
      const needle = pickerFilter.trim().toLowerCase();
      const smart = isSmartMode();
      for (const group of changedGroup ? [changedGroup] : pickerData || []) {
        const section = changedGroup ? [...host.children].find(node => node.dataset.cli === group.cli) : el(doc, 'div', 'rc-picker-section');
        if (!section) continue;
        section.dataset.cli = group.cli;
        section.replaceChildren();
        if (!changedGroup) host.append(section);
        if (smart && BORROWED_ONLY_CLIS.has(group.cli)) continue;
        const visibleItems = smart
          ? group.items.filter(item => isNativeLine(item.providerId) || isOriginalProviderForCli(item.provider, group.cli))
          : group.items;
        const items = visibleItems.filter(item => !needle || `${item.label} ${item.model}`.toLowerCase().includes(needle));
        if (group.error) {
          const head = el(doc, 'div', 'rc-picker-group');
          head.append(mark(doc, group.cli, 's'), el(doc, 'span', null, cliChoiceLabel(group.cli)));
          section.append(head);
          const failure = el(doc, 'div', 'rc-picker-error');
          failure.append(el(doc, 'span', null, tt('runConfigLoadFailed', '线路列表加载失败')));
          const retry = el(doc, 'button', 'rc-retry', tt('runConfigRetry', '重试'));
          retry.type = 'button';
          retry.onclick = () => { catalogErrors.delete(group.cli); pickerData = null; refresh(); };
          failure.append(retry);
          section.append(failure);
          continue;
        }
        if (!items.length) continue;
        const head = el(doc, 'div', 'rc-picker-group');
        head.append(mark(doc, group.cli, 's'), el(doc, 'span', null, cliChoiceLabel(group.cli)));
        if (group.native) head.append(el(doc, 'em', null, tt('runConfigNativeNote', '上面的线路也都能跑')));
        section.append(head);
        for (const item of items) {
          const rowNode = el(doc, 'button', 'rc-picker-item');
          rowNode.type = 'button';
          const already = pooled.has(`${item.cli}\n${item.providerId}`);
          if (already) rowNode.classList.add('is-pooled');
          rowNode.append(el(doc, 'span', 'rc-picker-name', item.label), el(doc, 'span', 'rc-picker-model', item.model || ''));
          const itemLimit = limitBadge(item.provider);
          if (itemLimit) rowNode.append(itemLimit);
          if (already) rowNode.append(el(doc, 'span', 'rc-picker-right', `✓ ${tt('runConfigInPool', '已在池里')}`));
          rowNode.onclick = () => onAddRow(item);
          section.append(rowNode);
        }
      }
      host.scrollTop = keepScroll;
    }

    async function render() {
      const keepTop = dialog.scrollTop;
      const keepFilter = pickerListHost ? pickerListHost.scrollTop : 0;
      pickerHost.replaceChildren();
      show(pickerHost, pickerOpen);
      addButton.classList.toggle('on', pickerOpen);
      if (!pickerOpen || isClosed()) { pickerListHost = null; return null; }
      const search = el(doc, 'input', 'rc-search');
      search.type = 'search';
      search.placeholder = tt('runConfigSearchLine', '搜索线路或模型…');
      search.value = pickerFilter;
      search.oninput = () => { pickerFilter = search.value; renderList(); };
      const host = pickerListHost = el(doc, 'div', 'rc-picker-list');
      pickerHost.append(search, host);
      try { search.focus({ preventScroll: true }); } catch (_) { search.focus(); }
      dialog.scrollTop = keepTop;
      if (!pickerData) {
        host.append(el(doc, 'p', 'rc-faint', tt('runConfigLoading', '正在读取线路…')));
        const data = await loadPickerData();
        if (isClosed() || !dialog.open || !pickerOpen || pickerListHost !== host) return null;
        pickerData = data;
      }
      const currentTop = dialog.scrollTop;
      renderList();
      host.scrollTop = keepFilter;
      dialog.scrollTop = currentTop;
      return host;
    }

    async function refresh() {
      const host = await render();
      if (!host) return;
      const group = pickerData.find(item => item.cli === 'opencode');
      if (!group || group.items.length) return;
      await aiApi.refreshOpenCodeModels();
      if (isClosed() || !dialog.open || !pickerOpen || pickerListHost !== host) return;
      const items = nativePickerItems();
      if (items.length) { group.items = items; renderList(group); }
    }

    addButton.onclick = () => { pickerOpen = !pickerOpen; return refresh(); };
    return {
      addButton,
      pickerHost,
      isOpen: () => pickerOpen,
      invalidate: () => { pickerData = null; },
      render,
      renderList,
    };
  }

  return Object.freeze({ BORROWED_ONLY_CLIS, createLinePicker, createSubagentSection, OFFICIAL_GLOBAL_SMART_PRESET_ID, SMART_RULE_PRESETS, toggleSmartRulePreset, collectPrimarySmartLines, createJevPanel, createAccountSection, createCatalogLoader, createGuideFlags, createModelCatalogSync, createOfficialOverrideStore, createPresetMatcher, createModelPicker, createPoolList, createSmartExcludeList, createSmartSection, createSubagentSummaries, effortChoiceLabel, isOfficialPreset, isOriginalProviderForCli, jevFieldsFromRouting, mergeWithOfficialPresets, officialOverrideOf, officialPresetBase, officialPresets, poolRows, pillText, routeLabel, routingFromPresetJev, reasoningValues, renderPresetBar, samePool, poolIsSubset, reasoningPreferences, renderEffortPicker, syncOptions });
});
