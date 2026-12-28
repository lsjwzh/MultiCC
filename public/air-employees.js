'use strict';

// Air「虚拟员工」原生管理面板（路线 B：保留任务主干，按需挂载专职执行人）。
// 后端全部走 Rust Gateway 原生路由 /api/employees*，不依赖 Node Express 新增路由。
(function initAirEmployees(root) {
  if (!root || !root.document) return;
  const document = root.document;
  const make = (tag, text, className) => {
    const node = document.createElement(tag);
    if (text != null) node.textContent = text;
    if (className) node.className = className;
    return node;
  };
  let employees = null;
  let pendingMap = {};
  let activeLeases = [];
  let includeArchived = false;
  let selectedId = null;
  let detailData = null;
  let listVersion = 0;
  let detailVersion = 0;
  let taskRequestVersion = 0;
  let countVersion = 0;
  let lastCursor = null;
  let taskPage = null;
  let taskCounts = {};
  let editing = null; // null | 'new' | EmployeeRecord
  let contextRef = null;
  let styleNode = null;
  let providerList = null; // null=未加载，[]=目录不可用（回退自由文本）

  // 线路目录只拉一次，所有员工编辑表单共享；失败缓存为空列表，表单回退为文本输入。
  function loadProviderRoutes() {
    if (providerList) return Promise.resolve(providerList);
    return contextRef.api('/api/providers').then(data => {
      providerList = (Array.isArray(data?.providers) ? data.providers : [])
        .map(p => ({
          id: typeof p?.id === 'string' ? p.id : '',
          appType: typeof p?.appType === 'string' ? p.appType : '',
          name: typeof p?.name === 'string' ? p.name : '',
        }))
        .filter(p => p.id);
      return providerList;
    }).catch(() => { providerList = []; return providerList; });
  }

  function ensureStyle() {
    if (styleNode) return styleNode;
    styleNode = document.createElement('style');
    styleNode.textContent = `
.air-emp { display: grid; grid-template-columns: minmax(0, 1fr); gap: 14px; min-width: 0; }
.air-emp-bar { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 10px; }
.air-emp-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(290px, 1fr)); gap: 12px; }
.air-emp-card { display: grid; gap: 8px; padding: 14px 15px; border: 1px solid var(--hairline); border-radius: 14px; background: #fff; box-shadow: var(--shadow-1); cursor: pointer; }
.air-emp-card:hover { border-color: #9ec5f8; }
.air-emp-card.is-archived { opacity: .66; }
.air-emp-head { display: flex; align-items: center; gap: 10px; }
.air-emp-av { width: 38px; height: 38px; border-radius: 11px; display: grid; place-items: center; font-size: 20px; background: var(--panel-soft); border: 1px solid var(--hairline); flex: 0 0 38px; }
.air-emp-name { font-size: 14px; font-weight: 650; color: var(--text); }
.air-emp-sub { font-size: 11.5px; color: var(--muted); }
.air-emp-chips { display: flex; flex-wrap: wrap; gap: 5px; }
.air-emp-chip { font-size: 10.5px; padding: 2px 7px; border-radius: 6px; background: #f2f6fb; border: 1px solid #e1eaf4; color: #3b516b; }
.air-emp-chip.is-lock { background: #fff7ed; border-color: #fed7aa; color: #9a3412; }
.air-emp-chip.is-pending { background: #f1f0ff; border-color: #d4ceff; color: #5b4fe9; font-weight: 600; }
.air-emp-panel { display: grid; grid-template-columns: minmax(0, 1fr); gap: 10px; min-width: 0; padding: 14px 16px; border: 1px solid var(--hairline); border-radius: 14px; background: #fff; box-shadow: var(--shadow-1); }
.air-emp-form { display: grid; grid-template-columns: minmax(0, 1fr); gap: 10px; min-width: 0; }
.air-emp-options { border-top: 1px solid var(--hairline); padding-top: 10px; }
.air-emp-options > summary { cursor: pointer; font-size: 13px; }
.air-emp-option-fields { display: grid; gap: 10px; margin-top: 10px; }
.air-emp-row2 { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(200px, 100%), 1fr)); gap: 10px; min-width: 0; }
.air-emp-field { display: grid; gap: 4px; font-size: 12px; color: var(--muted); min-width: 0; }
.air-emp-form input, .air-emp-form select, .air-emp-form textarea { width: 100%; box-sizing: border-box; min-width: 0; }
.air-emp-item { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 8px; padding: 9px 11px; border: 1px solid var(--hairline); border-radius: 10px; background: var(--panel-soft); font-size: 12.5px; }
.air-emp-actions { display: flex; flex-wrap: wrap; gap: 6px; }
`;
    return styleNode;
  }

  function btn(label, onClick, cls = '') {
    const b = make('button', label, cls);
    b.type = 'button';
    b.onclick = async event => {
      if (b.disabled) return;
      b.disabled = true;
      try { await onClick(event); }
      catch (error) { contextRef?.notice?.(error?.message || t('airEmpLoadFail')); }
      finally { b.disabled = false; }
    };
    return b;
  }

  function parseCsv(text) {
    return String(text || '').split(/[,，\n]+/).map(s => s.trim()).filter(Boolean);
  }

  function pageUrl(id, page, status = 'all', limit = 20) {
    const query = new URLSearchParams({ assignee: id, status, page: String(page), limit: String(limit) });
    return `/api/air/page?${query}`;
  }

  async function loadCounts(ctx, list, version) {
    let cursor = 0;
    async function worker() {
      while (cursor < list.length) {
        const emp = list[cursor++];
        try {
          const page = await ctx.api(pageUrl(emp.id, 1, 'recent', 1));
          if (version !== countVersion) return;
          if (!Number.isSafeInteger(page?.total) || page.total < 0) throw new Error('invalid task count');
          taskCounts[emp.id] = { total: page.total };
        } catch (error) {
          if (version !== countVersion) return;
          taskCounts[emp.id] = { error: error?.message || '' };
        }
        if (!editing) paint(document.getElementById('admin-content'));
      }
    }
    await Promise.all(Array.from({ length: Math.min(4, list.length) }, worker));
  }

  async function loadTaskPage(id, page = 1) {
    const version = ++taskRequestVersion;
    const ctx = contextRef;
    taskPage = { loading: true, page };
    if (!editing) paint(document.getElementById('admin-content'));
    try {
      const result = await ctx.api(pageUrl(id, page));
      if (version !== taskRequestVersion || selectedId !== id) return;
      if (!Array.isArray(result?.tasks) || !Number.isSafeInteger(result.total) || result.total < 0
          || !Number.isSafeInteger(result.page) || !Number.isSafeInteger(result.pages)) throw new Error('invalid task page');
      taskPage = result;
    } catch (error) {
      if (version !== taskRequestVersion || selectedId !== id) return;
      taskPage = { error: error?.message || '', page };
    }
    if (!editing) paint(document.getElementById('admin-content'));
  }

  async function loadList(ctx) {
    contextRef = ctx || contextRef;
    if (!contextRef) return;
    const version = ++listVersion;
    countVersion++;
    taskCounts = {};
    try {
      const res = await contextRef.api(`/api/employees${includeArchived ? '?includeArchived=1' : ''}`);
      if (version !== listVersion) return;
      employees = Array.isArray(res?.employees) ? res.employees : [];
      taskCounts = {};
      pendingMap = res?.pendingSuggestions || {};
      activeLeases = Array.isArray(res?.activeLeases) ? res.activeLeases : [];
      root.MultiCCAirEmployeePicker?.setCache?.(employees);
      void loadCounts(contextRef, employees, ++countVersion);
    } catch (error) {
      if (version !== listVersion) return;
      employees = employees || [];
      contextRef.notice?.(t('airEmpLoadFail') + (error?.message ? `：${error.message}` : ''));
    }
    if (!editing) paint(document.getElementById('admin-content'));
  }

  async function loadDetail(id) {
    if (!contextRef || !id) return;
    selectedId = id;
    detailData = null;
    editing = null;
    const version = ++detailVersion;
    void loadTaskPage(id);
    try {
      const detail = await contextRef.api(`/api/employees/${encodeURIComponent(id)}`);
      if (version !== detailVersion || selectedId !== id) return;
      detailData = detail;
    } catch (error) {
      if (version !== detailVersion || selectedId !== id) return;
      contextRef.notice?.(t('airEmpLoadFail') + (error?.message ? `：${error.message}` : ''));
    }
    paint(document.getElementById('admin-content'));
  }

  function renderForm(host, rec) {
    const isNew = !rec || rec === 'new';
    const cur = isNew ? {} : rec;
    const panel = make('section', null, 'air-emp-panel');
    panel.append(make('h3', isNew ? t('airEmpNew') : `${t('airEmpEdit')} · ${cur.name}`));
    const form = make('form', null, 'air-emp-form');
    const row1 = make('div', null, 'air-emp-row2');
    const fName = make('label', t('airEmpName'), 'air-emp-field');
    const iName = make('input'); iName.value = cur.name || ''; iName.required = true; fName.append(iName);
    const fAv = make('label', t('airEmpAvatar'), 'air-emp-field');
    const iAv = make('input'); iAv.value = cur.avatar || '👤'; fAv.append(iAv);
    const fTitle = make('label', t('airEmpTitle'), 'air-emp-field');
    const iTitle = make('input'); iTitle.value = cur.title || ''; fTitle.append(iTitle);
    const fDept = make('label', t('airEmpDept'), 'air-emp-field');
    const iDept = make('input'); iDept.value = cur.department || ''; fDept.append(iDept);
    row1.append(fAv, fTitle, fDept);

    const fPrompt = make('label', t('airEmpPrompt'), 'air-emp-field');
    const iPrompt = make('textarea'); iPrompt.rows = 4; iPrompt.value = cur.rolePrompt || ''; fPrompt.append(iPrompt);

    const fSp = make('label', t('airEmpSkillsPolicy'), 'air-emp-field');
    const sSp = make('select');
    sSp.append(new Option(t('airEmpSkillsAll'), 'all'), new Option(t('airEmpSkillsAllow'), 'allowlist'));
    sSp.value = cur.skillsPolicy || 'all';
    fSp.append(sSp);
    const fSkills = make('label', t('airEmpAllowedSkills'), 'air-emp-field');
    const iSkills = make('input'); iSkills.value = (cur.allowedSkills || []).join(', '); fSkills.append(iSkills);
    const skillPreference = make('div', null, 'air-emp-option-fields');
    skillPreference.append(fSkills, make('small', t('airEmpSkillsPolicyHint')));
    const skillDetails = make('div');
    skillDetails.append(skillPreference);
    sSp.onchange = () => { skillDetails.hidden = sSp.value !== 'allowlist'; };
    sSp.onchange();

    const options = make('details', null, 'air-emp-options');
    options.append(make('summary', t('airEmpMoreSettings')));
    const optionFields = make('div', null, 'air-emp-option-fields');
    optionFields.append(row1, fSp, skillDetails);
    options.append(optionFields);

    // 默认运行配置：一份「原子偏好」——以 CLI 为键，model/effort/provider 都是它的
    // 从属字段，只在同属一个 CLI 时才有意义。派活时在 composer 里改选 CLI，本次以
    // composer 为准（后端 task_defaults 跨 CLI 时整组丢弃从属默认，不会拼错配）。
    const storedRuntime = (cur.runtime && typeof cur.runtime === 'object' && !Array.isArray(cur.runtime)) ? cur.runtime : {};
    const storedCli = typeof storedRuntime.cli === 'string' ? storedRuntime.cli : '';
    const runtimeCliOptions = [...new Set([
      ...(Array.isArray(contextRef?.data?.clis) ? contextRef.data.clis : []),
      ...(storedCli ? [storedCli] : []),
    ])];
    const runtimeRow1 = make('div', null, 'air-emp-row2');
    const fRCli = make('label', t('airEmpRuntimeCli'), 'air-emp-field');
    const sRCli = make('select');
    sRCli.append(new Option(t('airEmpRuntimeNone'), ''));
    for (const cli of runtimeCliOptions) sRCli.append(new Option(cli, cli));
    sRCli.value = storedCli;
    fRCli.append(sRCli);
    // 线路（Provider）：下拉预设 + 显式「智能选线」首项，减少手填线路 ID；
    // 选项按所选 CLI 的族过滤。目录不可用（旧服务端）时回退为自由文本。
    const storedProvider = typeof storedRuntime.provider === 'string' ? storedRuntime.provider : '';
    const fRProvider = make('label', t('airEmpRuntimeProvider'), 'air-emp-field');
    const iRProvider = make('select');
    const iRProviderText = make('input'); iRProviderText.placeholder = t('airEmpRuntimeProviderPlaceholder'); iRProviderText.hidden = true;
    fRProvider.append(iRProvider, iRProviderText);
    const providerValue = () => (iRProviderText.hidden ? iRProvider.value : iRProviderText.value.trim());
    function fillProviderOptions() {
      const cli = sRCli.value;
      const family = cli ? (root.MultiCCProviderCatalog?.cliFamilyOf?.(cli) || cli) : '';
      const current = providerValue();
      iRProvider.replaceChildren(new Option(t('airEmpRuntimeSmart'), ''));
      const ids = new Set(['']);
      for (const p of providerList || []) {
        if (family && p.appType !== family) continue;
        if (ids.has(p.id)) continue;
        ids.add(p.id);
        iRProvider.append(new Option(p.name && p.name !== p.id ? `${p.name} · ${p.id}` : p.id, p.id));
      }
      // 存档线路不在目录时也要能保留（与 CLI 下拉并集存档值一致）。
      if (storedProvider && !ids.has(storedProvider)) iRProvider.append(new Option(storedProvider, storedProvider));
      const keep = [...iRProvider.options].some(o => o.value === current);
      iRProvider.value = keep ? current : (sRCli.value === storedCli ? storedProvider : '');
    }
    fillProviderOptions();
    void loadProviderRoutes().then(() => {
      if (!iRProvider.isConnected) return;
      if (!providerList.length) {
        iRProvider.hidden = true;
        iRProviderText.hidden = false;
        iRProviderText.value = storedProvider;
        return;
      }
      fillProviderOptions();
    });
    runtimeRow1.append(fRCli, fRProvider);

    const runtimeRow2 = make('div', null, 'air-emp-row2');
    const fRModel = make('label', t('airEmpRuntimeModel'), 'air-emp-field');
    const iRModel = make('input'); iRModel.value = typeof storedRuntime.model === 'string' ? storedRuntime.model : ''; iRModel.placeholder = t('airEmpRuntimeModelPlaceholder'); fRModel.append(iRModel);
    const fREffort = make('label', t('airEmpRuntimeEffort'), 'air-emp-field');
    const sREffort = make('select');
    sREffort.append(new Option(t('airEmpRuntimeEffortDefault'), ''));
    for (const effort of ['low', 'medium', 'high', 'xhigh', 'max']) sREffort.append(new Option(effort, effort));
    sREffort.value = ['low', 'medium', 'high', 'xhigh', 'max'].includes(storedRuntime.effort) ? storedRuntime.effort : '';
    fREffort.append(sREffort);
    runtimeRow2.append(fRModel, fREffort);

    // 切换到与存档不同的 CLI 时清空从属字段（原子性：不把旧 CLI 的模型/强度/线路带进新 CLI）。
    sRCli.onchange = () => {
      if (sRCli.value !== storedCli) {
        iRModel.value = '';
        sREffort.value = '';
        iRProvider.value = '';
        iRProviderText.value = '';
      }
      fillProviderOptions();
    };

    function buildRuntime() {
      const cli = sRCli.value;
      if (!cli) return {};
      const runtime = { cli };
      if (cli === storedCli) {
        // 同 CLI：保留表单里没有的存档键（providerSelection/subagent 等），不静默丢失。
        for (const [key, value] of Object.entries(storedRuntime)) {
          if (!(key in runtime)) runtime[key] = value;
        }
      } else {
        // 跨 CLI 只保留与具体 CLI 无关的偏好（子任务与无人值守默认不随 CLI 变化）。
        for (const key of ['preferSubtasks', 'unattendedDefault', 'unattendedMaxMinutes']) {
          if (storedRuntime[key] !== undefined) runtime[key] = storedRuntime[key];
        }
      }
      const model = iRModel.value.trim();
      if (model) runtime.model = model; else delete runtime.model;
      if (sREffort.value) runtime.effort = sREffort.value; else delete runtime.effort;
      const provider = providerValue();
      if (provider) runtime.provider = provider; else delete runtime.provider;
      return runtime;
    }

    const actions = make('div', null, 'air-emp-actions');
    const submit = make('button', t('airEmpSave'), 'primary'); submit.type = 'submit';
    actions.append(submit, btn(t('airEmpCancel'), () => { editing = null; paint(host); }));

    optionFields.append(runtimeRow2, make('small', t('airEmpRuntimeHint')));
    form.append(fName, fPrompt, runtimeRow1, options, actions);
    form.onsubmit = async ev => {
      ev.preventDefault();
      const payload = {
        name: iName.value.trim(),
        avatar: iAv.value.trim() || '👤',
        title: iTitle.value.trim(),
        department: iDept.value.trim(),
        rolePrompt: iPrompt.value,
        skillsPolicy: sSp.value,
        allowedSkills: parseCsv(iSkills.value),
        runtime: buildRuntime(),
      };
      try {
        if (isNew) {
          const r = await contextRef.api('/api/employees', payload, 'POST');
          selectedId = r?.employee?.id || null;
        } else {
          payload.expectedVersion = cur.version;
          await contextRef.api(`/api/employees/${encodeURIComponent(cur.id)}`, payload, 'PATCH');
          selectedId = cur.id;
        }
        editing = null;
        contextRef.notice?.(t('airEmpSaved'));
        await loadList(contextRef);
        if (selectedId) await loadDetail(selectedId);
      } catch (error) {
        contextRef.notice?.(error?.message || t('airEmpLoadFail'));
      }
    };
    panel.append(form);
    return panel;
  }

  function renderDetail(host) {
    const emp = detailData?.employee;
    if (!emp) return make('p', t('airEmpLoadFail'), 'admin-empty');
    const wrap = make('div', null, 'air-emp');
    const bar = make('div', null, 'air-emp-bar');
    bar.append(btn(`← ${t('airEmpBack')}`, () => { detailVersion++; taskRequestVersion++; selectedId = null; detailData = null; taskPage = null; paint(host); }));
    const right = make('div', null, 'air-emp-actions');
    right.append(btn(t('airEmpEdit'), () => { editing = emp; paint(host); }));
    right.append(btn(emp.archivedAt ? t('airEmpRestore') : t('airEmpArchive'), async () => {
      const op = emp.archivedAt ? 'restore' : 'archive';
      await contextRef.api(`/api/employees/${encodeURIComponent(emp.id)}/${op}`, {}, 'POST');
      await loadList(contextRef);
      await loadDetail(emp.id);
    }));
    bar.append(right);
    wrap.append(bar);

    const profile = make('section', null, 'air-emp-panel');
    const head = make('div', null, 'air-emp-head');
    head.append(make('div', emp.avatar || '👤', 'air-emp-av'));
    const meta = make('div');
    meta.append(make('div', emp.name, 'air-emp-name'), make('div', [emp.title, emp.department].filter(Boolean).join(' · ') || emp.id, 'air-emp-sub'));
    head.append(meta);
    profile.append(head);
    const chips = make('div', null, 'air-emp-chips');
    const empRuntime = emp.runtime || {};
    if (emp.skillsPolicy === 'allowlist' && emp.allowedSkills?.length) {
      chips.append(make('span', `${t('airEmpSkillsAllow')} · ${emp.allowedSkills.join(', ')}`, 'air-emp-chip'));
    }
    if (empRuntime.cli) {
      chips.append(make('span', `⚙ ${t('airEmpRuntimeDefault')}: ${empRuntime.cli}${empRuntime.model ? ` · ${empRuntime.model}` : ''}${empRuntime.effort ? ` · ${empRuntime.effort}` : ''}`, 'air-emp-chip'));
    }
    if (chips.children.length) profile.append(chips);
    wrap.append(profile);

    // 1. 待采纳结单经验建议（用户拍板 1-A）
    const pendingList = (detailData.suggestions || []).filter(s => s.status === 'pending');
    const sugPanel = make('section', null, 'air-emp-panel');
    sugPanel.append(make('h3', `${t('airEmpSuggestionsTitle')} (${pendingList.length})`));
    if (!pendingList.length) {
      sugPanel.append(make('small', t('airEmpSuggestionsEmpty')));
    } else {
      for (const s of pendingList) {
        const row = make('div', null, 'air-emp-item');
        row.append(make('span', s.content));
        const acts = make('div', null, 'air-emp-actions');
        acts.append(
          btn(t('airEmpSuggestionAccept'), async () => {
            await contextRef.api(`/api/employees/${encodeURIComponent(emp.id)}/suggestions/${encodeURIComponent(s.id)}/accept`, {}, 'POST');
            await loadList(contextRef);
            await loadDetail(emp.id);
          }, 'primary'),
          btn(t('airEmpSuggestionDismiss'), async () => {
            await contextRef.api(`/api/employees/${encodeURIComponent(emp.id)}/suggestions/${encodeURIComponent(s.id)}/dismiss`, {}, 'POST');
            await loadList(contextRef);
            await loadDetail(emp.id);
          })
        );
        row.append(acts);
        sugPanel.append(row);
      }
    }
    wrap.append(sugPanel);

    // 2. 第 7 层个人长期记忆
    const memPanel = make('section', null, 'air-emp-panel');
    const memEntries = detailData.memory?.entries || [];
    memPanel.append(make('h3', `${t('airEmpMemoryTitle')} (${memEntries.length})`));
    if (!memEntries.length) {
      memPanel.append(make('small', t('airEmpMemoryEmpty')));
    } else {
      for (const entry of memEntries) {
        const row = make('div', null, 'air-emp-item');
        row.append(make('span', entry));
        row.append(btn('✕', async () => {
          await contextRef.api(`/api/employees/${encodeURIComponent(emp.id)}/memory/action`, { action: 'remove', oldText: entry }, 'POST');
          await loadDetail(emp.id);
        }));
        memPanel.append(row);
      }
    }
    const addRow = make('div', null, 'air-emp-actions');
    const inp = make('input'); inp.placeholder = t('airEmpMemoryPlaceholder'); inp.style.flex = '1';
    addRow.append(inp, btn(t('airEmpMemoryAdd'), async () => {
      const content = inp.value.trim();
      if (!content) return;
      await contextRef.api(`/api/employees/${encodeURIComponent(emp.id)}/memory/action`, { action: 'add', content }, 'POST');
      inp.value = '';
      await loadDetail(emp.id);
    }, 'primary'));
    memPanel.append(addRow);
    wrap.append(memPanel);

    // 3. 活跃设备锁与手动释放
    const leases = detailData.activeLeases || [];
    if (leases.length) {
      const lockPanel = make('section', null, 'air-emp-panel');
      lockPanel.append(make('h3', `${t('airEmpLocksTitle')} (${leases.length})`));
      for (const lease of leases) {
        const row = make('div', null, 'air-emp-item');
        row.append(make('span', `🔒 ${lease.resourceKey} · ${lease.taskId}`));
        if (lease.migrationProtected) row.append(make('small', t('airEmpLegacyLockWarning')));
        row.append(btn(t('airEmpLockRelease'), async () => {
          if (lease.migrationProtected && (typeof root.confirm !== 'function' || !root.confirm(t('airEmpLegacyLockConfirm')))) return;
          await contextRef.api(`/api/employees/${encodeURIComponent(emp.id)}/locks/release`, { resourceKey: lease.resourceKey }, 'POST');
          await loadList(contextRef);
          await loadDetail(emp.id);
        }));
        lockPanel.append(row);
      }
      wrap.append(lockPanel);
    }

    // 4. 名下标准 Air 任务从服务端筛选，不能把首页最近任务缓存当成全量。
    const taskPanel = make('section', null, 'air-emp-panel');
    taskPanel.append(make('h3', `${t('airEmpTasksTitle')}${Number.isSafeInteger(taskPage?.total) ? ` (${taskPage.total})` : ''}`));
    if (!taskPage || taskPage.loading) {
      taskPanel.append(make('small', t('loading')));
    } else if (taskPage.error !== undefined) {
      taskPanel.append(make('small', t('airAdminLoadFailed', { message: taskPage.error })),
        btn(t('retry'), () => loadTaskPage(emp.id, taskPage.page)));
    } else if (!taskPage.tasks.length) {
      taskPanel.append(make('small', t('airEmpTasksEmpty')));
    } else {
      for (const tk of taskPage.tasks) {
        const row = make('div', null, 'air-emp-item');
        row.style.cursor = 'pointer';
        const wt = root.MultiCCAirAdmin?.worktreeChangeBadge?.(tk);
        row.append(make('strong', tk.title || tk.id), ...(wt ? [wt] : []), make('small', tk.status || ''));
        row.onclick = () => contextRef.navigate?.(tk.dirId || contextRef.directoryId, tk.id);
        taskPanel.append(row);
      }
    }
    if (taskPage && !taskPage.loading && taskPage.error === undefined && taskPage.pages > 1) {
      const actions = make('div', null, 'air-emp-actions');
      const prev = btn(t('airTaskPagePrev'), () => loadTaskPage(emp.id, taskPage.page - 1));
      const next = btn(t('airTaskPageNext'), () => loadTaskPage(emp.id, taskPage.page + 1));
      prev.disabled = taskPage.page <= 1; next.disabled = taskPage.page >= taskPage.pages;
      actions.append(prev, make('small', t('airTaskPageOf', { page: taskPage.page, total: taskPage.pages })), next);
      taskPanel.append(actions);
    }
    wrap.append(taskPanel);
    return wrap;
  }

  function paint(host) {
    if (!host || contextRef?.isActive?.() === false) return;
    host.replaceChildren(ensureStyle());
    const rootBox = make('div', null, 'air-emp');
    if (editing) {
      rootBox.append(renderForm(host, editing));
      host.append(rootBox);
      return;
    }
    if (selectedId && detailData) {
      rootBox.append(renderDetail(host));
      host.append(rootBox);
      return;
    }
    const bar = make('div', null, 'air-emp-bar');
    const left = make('label', null, 'air-emp-actions');
    const chk = make('input'); chk.type = 'checkbox'; chk.checked = includeArchived; chk.style.width = 'auto';
    chk.onchange = () => { includeArchived = chk.checked; void loadList(contextRef); };
    left.append(chk, make('span', t('airEmpShowArchived')));
    bar.append(left, btn(`＋ ${t('airEmpNew')}`, () => { editing = 'new'; paint(host); }, 'primary'));
    rootBox.append(bar);

    const list = employees || [];
    if (!list.length) {
      rootBox.append(make('p', t('airEmpEmpty'), 'admin-empty'));
      host.append(rootBox);
      return;
    }
    const grid = make('div', null, 'air-emp-grid');
    for (const emp of list) {
      const card = make('div', null, `air-emp-card${emp.archivedAt ? ' is-archived' : ''}`);
      card.onclick = () => void loadDetail(emp.id);
      const head = make('div', null, 'air-emp-head');
      head.append(make('div', emp.avatar || '👤', 'air-emp-av'));
      const copy = make('div');
      copy.append(make('div', emp.name, 'air-emp-name'), make('div', [emp.title, emp.department].filter(Boolean).join(' · ') || emp.id, 'air-emp-sub'));
      head.append(copy);
      card.append(head);
      const chips = make('div', null, 'air-emp-chips');
      const count = taskCounts[emp.id];
      const countLabel = count?.error !== undefined ? t('airAdminLoadFailed', { message: count.error })
        : count ? String(count.total) : t('loading');
      chips.append(make('span', `${t('airEmpTasksTitle')} ${countLabel}`, 'air-emp-chip'));
      if (count?.error !== undefined) chips.append(btn(t('retry'), event => { event.stopPropagation(); return loadList(contextRef); }));
      if (pendingMap[emp.id]) {
        chips.append(make('span', `💡 ${pendingMap[emp.id]}`, 'air-emp-chip is-pending'));
      }
      const held = activeLeases.filter(l => l.employeeId === emp.id).length;
      if (held) chips.append(make('span', `🔒 ${held}`, 'air-emp-chip is-lock'));
      card.append(chips);
      grid.append(card);
    }
    rootBox.append(grid);
    host.append(rootBox);
  }

  function render(host, context) {
    contextRef = context;
    const cursor = context?.data?.cursor || null;
    if (employees && cursor && lastCursor && cursor !== lastCursor) {
      taskCounts = {};
      void loadCounts(context, employees, ++countVersion);
      if (selectedId && detailData) void loadTaskPage(selectedId, taskPage?.page || 1);
    }
    lastCursor = cursor;
    // 页面可能因任务摘要推送重绘；保留正在编辑的未提交输入。
    if (!(editing && host?.querySelector?.('.air-emp-form'))) paint(host);
    if (employees == null) void loadList(context);
  }
  function refresh() {
    if (contextRef) void loadList(contextRef);
  }
  function listCached() { return employees || []; }

  function openTaskAssignDialog(task, navigate, options) {
    const api = options?.api;
    if (!task?.id || typeof api !== 'function') return;
    const currentId = task.assigneeEmployeeId || '';
    const dialog = make('dialog', null, 'air-emp-dialog');
    const form = make('form', null, 'air-emp-form');
    const heading = make('h2', t('airEmpPickerLabel'));
    const note = make('p', t('airEmpAssignNote'));
    const select = make('select');
    select.setAttribute('aria-label', t('airEmpPickerLabel'));
    select.append(new Option(`👤 ${t('airEmpPickerNone')}`, ''));
    select.disabled = true;
    const error = make('p');
    error.setAttribute('role', 'alert');
    const actions = make('div', null, 'air-emp-actions');
    const save = make('button', t('airEmpAssignSave'), 'primary');
    save.type = 'submit';
    save.disabled = true;
    const cancel = make('button', t('airEmpCancel'));
    cancel.type = 'button';
    cancel.onclick = () => dialog.close();
    if (currentId && typeof navigate === 'function') {
      const profile = make('button', t('airEmpViewProfile'));
      profile.type = 'button';
      profile.onclick = () => {
        dialog.close();
        navigate();
        void loadDetail(currentId);
      };
      actions.append(profile);
    }
    actions.append(cancel, save);
    form.append(heading, note, select, error, actions);
    dialog.append(form);
    dialog.addEventListener('close', () => dialog.remove(), { once: true });
    document.body.append(dialog);
    dialog.showModal();

    api('/api/employees').then(res => {
      if (!dialog.isConnected) return;
      const list = (Array.isArray(res?.employees) ? res.employees : []).filter(e => !e.archivedAt);
      root.MultiCCAirEmployeePicker?.setCache?.(list);
      select.replaceChildren(new Option(`👤 ${t('airEmpPickerNone')}`, ''));
      for (const emp of list) {
        select.append(new Option(`${emp.avatar || '👤'} ${emp.name}${emp.title ? ` · ${emp.title}` : ''}`, emp.id));
      }
      if (currentId && !list.some(e => e.id === currentId)) {
        const cur = task.assignee || task.assigneeSnapshot;
        select.append(new Option(`${cur?.avatar || '👤'} ${cur?.name || currentId}`, currentId));
      }
      select.value = currentId;
      select.disabled = false;
      save.disabled = false;
    }).catch(e => {
      if (dialog.isConnected) error.textContent = e?.message || t('airEmpLoadFail');
    });

    form.onsubmit = async event => {
      event.preventDefault();
      save.disabled = true;
      error.textContent = '';
      try {
        const nextId = select.value || null;
        await api(`/api/air/tasks/${encodeURIComponent(task.id)}/employee`, { assigneeEmployeeId: nextId });
        dialog.close();
        await options?.onAssigned?.();
      } catch (e) {
        error.textContent = e?.message || t('airEmpLoadFail');
      } finally {
        save.disabled = false;
      }
    };
  }

  function renderTaskBadge(element, task, navigate, options) {
    if (!element) return;
    const id = task?.assigneeEmployeeId;
    const canAssign = Boolean(options?.canAssign && typeof options?.api === 'function' && task?.id);
    element.hidden = !id && !canAssign;
    if (!id && !canAssign) return;
    if (id) {
      const employee = task.assignee || task.assigneeSnapshot;
      element.textContent = `${employee?.avatar || '👤'} ${employee?.name || id}`;
    } else {
      element.textContent = `👤 ${t('airEmpAssignBtn')}`;
    }
    element.onclick = () => {
      if (canAssign) {
        openTaskAssignDialog(task, navigate, options);
      } else if (id && typeof navigate === 'function') {
        navigate();
        void loadDetail(id);
      }
    };
  }

  root.MultiCCAirEmployees = { render, refresh, listCached, renderTaskBadge, openTaskAssignDialog };
})(typeof window !== 'undefined' ? window : globalThis);
