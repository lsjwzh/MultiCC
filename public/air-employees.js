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

  const EMOJI_PRESETS = ['🧑‍💻', '🛠️', '🧪', '🔍', '🎨', '📊', '📝', '🚀', '🛡️', '🤖', '🧭', '📦'];
  const RUNTIME_ALLOWED_KEYS = [
    'cli', 'provider', 'providerSelection', 'model', 'effort',
    'subagent', 'claudeWorkflow', 'preferSubtasks', 'unattendedDefault', 'unattendedMaxMinutes',
  ];
  const ROLE_TEMPLATES = [
    {
      id: 'frontend',
      label: '前端体验工程师',
      avatar: '🎨',
      title: '前端工程师',
      department: '产品研发',
      desc: '交互细节、响应式与页面走查',
      rolePrompt: '负责 Web 与移动端交互实现，优先保证信息层级清晰、操作链路短、改动小步可验证。',
    },
    {
      id: 'backend',
      label: 'Rust 后端主程',
      avatar: '🛠️',
      title: '系统架构师',
      department: '基础平台',
      desc: '核心模块、性能与并发安全',
      rolePrompt: '负责后端模块设计与性能优化，注重并发安全、向后兼容与回归测试。',
    },
    {
      id: 'qa',
      label: '质量与验收专员',
      avatar: '🧪',
      title: 'QA 工程师',
      department: '质量保障',
      desc: '边界用例、回归与真机走查',
      rolePrompt: '负责需求验收、边界条件复现与回归测试，输出可复现步骤和明确结论。',
    },
    {
      id: 'research',
      label: '调研与方案顾问',
      avatar: '🔍',
      title: '技术调研员',
      department: '策略研究',
      desc: '竞品分析、资料汇总与对比报告',
      rolePrompt: '负责多源信息检索、技术方案对比与可行性评估，结论优先并附依据与风险点。',
    },
  ];

  let employees = null;
  let pendingMap = {};
  let activeLeases = [];
  let includeArchived = false;
  let searchQuery = '';
  let selectedId = null;
  let detailData = null;
  let inlinePromptEditing = false;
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
  let skillCatalog = null; // null=未加载，Array<{name, description}>=已加载
  let skillCatalogPromise = null;

  function loadSkillCatalog() {
    if (Array.isArray(skillCatalog)) return Promise.resolve(skillCatalog);
    if (skillCatalogPromise) return skillCatalogPromise;
    if (!contextRef || typeof contextRef.api !== 'function') return Promise.resolve([]);
    skillCatalogPromise = contextRef.api('/api/agent-resources/skills').then(data => {
      const raw = Array.isArray(data?.skills) ? data.skills : [];
      const byName = new Map();
      for (const item of raw) {
        const name = typeof item?.name === 'string' ? item.name.trim() : '';
        if (!name) continue;
        const desc = typeof item?.description === 'string' ? item.description.trim() : '';
        if (!byName.has(name) || (!byName.get(name).description && desc)) {
          byName.set(name, { name, description: desc });
        }
      }
      skillCatalog = [...byName.values()].sort((a, b) => a.name.localeCompare(b.name));
      return skillCatalog;
    }).catch(() => {
      skillCatalog = [];
      return skillCatalog;
    }).finally(() => {
      skillCatalogPromise = null;
    });
    return skillCatalogPromise;
  }

  function ensureStyle() {
    if (styleNode) return styleNode;
    styleNode = document.createElement('style');
    styleNode.textContent = `
.air-emp { display: grid; grid-template-columns: minmax(0, 1fr); gap: 14px; min-width: 0; }
.air-emp-bar { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 10px; }
.air-emp-bar-left { display: flex; flex-wrap: wrap; align-items: center; gap: 10px; min-width: 0; }
.air-emp-search { width: 220px; max-width: 100%; }
.air-emp-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(290px, 1fr)); gap: 12px; }
.air-emp-card { display: grid; gap: 8px; padding: 14px 15px; border: 1px solid var(--hairline); border-radius: 14px; background: #fff; box-shadow: var(--shadow-1); cursor: pointer; }
.air-emp-card:hover { border-color: #9ec5f8; }
.air-emp-card.is-archived { opacity: .66; }
.air-emp-head { display: flex; align-items: center; gap: 10px; min-width: 0; }
.air-emp-head-meta { min-width: 0; flex: 1; }
.air-emp-av { width: 38px; height: 38px; border-radius: 11px; display: grid; place-items: center; font-size: 20px; background: var(--panel-soft); border: 1px solid var(--hairline); flex: 0 0 38px; }
.air-emp-name { font-size: 14px; font-weight: 650; color: var(--text); }
.air-emp-sub { font-size: 11.5px; color: var(--muted); }
.air-emp-prompt-preview { font-size: 12px; color: #4a5d75; display: -webkit-box; -webkit-line-clamp: 2; -webkit-box-orient: vertical; overflow: hidden; }
.air-emp-prompt-body { white-space: pre-wrap; color: #334155; font-size: 13px; line-height: 1.55; }
.air-emp-chips { display: flex; flex-wrap: wrap; gap: 5px; }
.air-emp-chip { font-size: 10.5px; padding: 2px 7px; border-radius: 6px; background: #f2f6fb; border: 1px solid #e1eaf4; color: #3b516b; }
.air-emp-chip.is-auto { color: #6b46b8; border-color: #ddd2f4; background: #f6f2ff; }
.air-emp-chip.is-lock { background: #fff7ed; border-color: #fed7aa; color: #9a3412; }
.air-emp-chip.is-pending { background: #f1f0ff; border-color: #d4ceff; color: #5b4fe9; font-weight: 600; }
.air-emp-panel { display: grid; grid-template-columns: minmax(0, 1fr); gap: 10px; min-width: 0; padding: 14px 16px; border: 1px solid var(--hairline); border-radius: 14px; background: #fff; box-shadow: var(--shadow-1); }
.air-emp-panel-head { display: flex; align-items: center; justify-content: space-between; gap: 8px; }
.air-emp-panel-head h3 { margin: 0; }
.air-emp-drawer-mask { position: fixed; inset: 0; background: rgba(15, 23, 42, .35); display: flex; justify-content: flex-end; z-index: 40; }
.air-emp-drawer { width: min(520px, 100vw); height: 100%; background: #fff; box-shadow: -8px 0 32px rgba(15, 23, 42, .16); display: flex; flex-direction: column; min-width: 0; }
.air-emp-drawer-head { padding: 15px 18px; border-bottom: 1px solid var(--hairline); display: flex; align-items: center; justify-content: space-between; gap: 10px; }
.air-emp-drawer-head h3 { margin: 0; font-size: 16px; }
.air-emp-form { display: grid; grid-template-columns: minmax(0, 1fr); gap: 12px; min-width: 0; padding: 16px 18px; overflow-y: auto; flex: 1; align-content: start; }
.air-emp-options { border: 1px solid var(--hairline); border-radius: 12px; padding: 10px 12px; background: #fafcff; }
.air-emp-options > summary { cursor: pointer; font-size: 13px; font-weight: 600; }
.air-emp-option-fields { display: grid; gap: 10px; margin-top: 10px; }
.air-emp-row2 { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(180px, 100%), 1fr)); gap: 10px; min-width: 0; }
.air-emp-field { display: grid; gap: 5px; font-size: 12px; color: var(--muted); min-width: 0; }
.air-emp-field-head { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 6px; }
.air-emp-form input, .air-emp-form select, .air-emp-form textarea { width: 100%; box-sizing: border-box; min-width: 0; }
.air-emp-tpl-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(190px, 100%), 1fr)); gap: 8px; }
.air-emp-tpl-btn { text-align: left; display: grid; gap: 2px; padding: 8px 10px; border-radius: 10px; border: 1px solid var(--hairline); background: var(--panel-soft); }
.air-emp-tpl-btn.is-active, .air-emp-tpl-btn:hover { border-color: #9ec5f8; background: #eff6ff; }
.air-emp-tpl-btn small { color: var(--muted); font-size: 11px; }
.air-emp-emoji-bar { display: flex; flex-wrap: wrap; gap: 6px; }
.air-emp-emoji-btn { width: 32px; height: 32px; padding: 0; display: grid; place-items: center; font-size: 17px; border-radius: 8px; }
.air-emp-emoji-btn.is-active { border-color: #2563eb; background: #eff6ff; }
.air-emp-runtime-card { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 8px; padding: 10px 12px; border: 1px solid var(--hairline); border-radius: 10px; background: #fff; }
.air-emp-runtime-pill { font-size: 12.5px; color: var(--text); font-weight: 500; }
.air-emp-runtime-pill.is-auto { color: #6b46b8; }
.air-emp-skill-box { display: grid; gap: 8px; }
.air-emp-skill-pills { display: flex; flex-wrap: wrap; gap: 6px; max-height: 160px; overflow-y: auto; padding: 8px; border: 1px solid var(--hairline); border-radius: 10px; background: #fff; }
.air-emp-skill-pill { font-size: 11.5px; padding: 3px 9px; border-radius: 999px; border: 1px solid var(--hairline); background: var(--panel-soft); color: var(--text); cursor: pointer; }
.air-emp-skill-pill.is-selected { background: #2563eb; border-color: #2563eb; color: #fff; }
.air-emp-auto-hint { font-size: 11.5px; color: #065f46; background: #ecfdf5; border: 1px solid #a7f3d0; border-radius: 8px; padding: 6px 9px; }
.air-emp-advisor-box { display: grid; gap: 6px; padding: 8px 10px; border: 1px solid #bfdbfe; border-radius: 10px; background: #f8fbff; font-size: 11.5px; }
.air-emp-advisor-head { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 6px; color: #1e40af; font-weight: 500; }
.air-emp-advisor-src { font-size: 10.5px; padding: 1px 6px; border-radius: 999px; background: #dbeafe; color: #1d4ed8; }
.air-emp-advisor-list { display: grid; gap: 5px; }
.air-emp-advisor-item { display: flex; flex-wrap: wrap; align-items: baseline; gap: 6px; line-height: 1.4; }
.air-emp-tier-badge { font-size: 10.5px; padding: 1px 6px; border-radius: 999px; background: #e5e7eb; color: #374151; }
.air-emp-tier-badge.is-core { background: #dbeafe; color: #1d4ed8; font-weight: 600; }
.air-emp-advisor-meta { font-size: 10.5px; color: var(--muted); }
.air-emp-advisor-reason { color: var(--text); }
.air-emp-item { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 8px; padding: 9px 11px; border: 1px solid var(--hairline); border-radius: 10px; background: var(--panel-soft); font-size: 12.5px; }
.air-emp-actions { display: flex; flex-wrap: wrap; gap: 6px; align-items: center; }
.air-emp-form-foot { display: flex; justify-content: flex-end; gap: 8px; padding-top: 8px; border-top: 1px solid var(--hairline); }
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
    return [...new Set(String(text || '').split(/[,，\n]+/).map(s => s.trim()).filter(Boolean))];
  }

  function sanitizeRuntime(raw) {
    if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return {};
    const cli = typeof raw.cli === 'string' ? raw.cli.trim() : '';
    const hasSelection = !!(raw.providerSelection && typeof raw.providerSelection === 'object');
    const keys = (cli || hasSelection) ? RUNTIME_ALLOWED_KEYS : ['unattendedDefault', 'unattendedMaxMinutes'];
    const clean = {};
    for (const key of keys) {
      const val = raw[key];
      if (val === undefined || val === null || val === '') continue;
      clean[key] = val;
    }
    return clean;
  }

  function summarizeRuntime(rt) {
    if (!rt || typeof rt !== 'object' || (!rt.cli && !rt.providerSelection)) {
      return { configured: false, tone: 'auto', text: `⚡ ${t('runConfigOfficialGlobalSmart')}` };
    }
    const cli = String(rt.cli);
    const catalogApi = root.MultiCCProviderCatalog;
    const pillApi = root.MultiCCRunConfig;
    if (pillApi && typeof pillApi.pillModel === 'function' && typeof pillApi.pillText === 'function') {
      const nativeRoute = catalogApi?.nativeRouteLabel?.(cli) || '';
      const rawRoute = rt.providerName || rt.provider || '';
      const route = nativeRoute || (catalogApi?.providerDisplayName ? catalogApi.providerDisplayName(rawRoute) : rawRoute) || t('airQuickDefaultRoute');
      const model = typeof root.runConfigModelLabel === 'function'
        ? root.runConfigModelLabel(cli, rt.model, rt.effort, rt.cliAccounts?.agy, t('airQuickDefaultModel'))
        : (rt.model || '');
      const view = pillApi.pillModel({
        current: { ...rt, cli },
        next: { ...rt, cli, model },
        pending: false,
        currentRoute: route,
        currentModel: model,
      });
      if (view) {
        const prefix = view.mark ? `${view.mark} ` : '';
        return { configured: true, tone: view.tone || 'fixed', text: `${prefix}${pillApi.pillText(view)}` };
      }
    }
    const isAuto = rt.providerSelection && rt.providerSelection.mode === 'auto';
    if (isAuto) {
      const count = Array.isArray(rt.providerSelection.candidates) ? rt.providerSelection.candidates.filter(c => c && c.enabled !== false).length : 0;
      return { configured: true, tone: 'auto', text: `⚡ ${t('airEmpRuntimeSmart')}${count ? ` (${count})` : ''}` };
    }
    const parts = [cli, rt.providerName || rt.provider, rt.model, rt.effort].filter(Boolean);
    return { configured: true, tone: 'fixed', text: parts.join(' · ') };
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
    inlinePromptEditing = false;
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
    let draftAvatar = cur.avatar || '🧑‍💻';
    let draftRuntime = (cur.runtime && typeof cur.runtime === 'object' && !Array.isArray(cur.runtime)) ? { ...cur.runtime } : {};
    let selectedSkills = new Set(Array.isArray(cur.allowedSkills) ? cur.allowedSkills.filter(Boolean) : []);
    let skillSearch = '';
    let activeTplId = '';
    let advisorReqSeq = 0;
    let advisorLoading = false;
    let advisorError = '';
    let advisorResult = null;
    let advisorTimer = null;
    let lastAdvisorSig = '';

    const mask = make('div', null, 'air-emp-drawer-mask');
    mask.onclick = ev => { if (ev.target === mask) { editing = null; paint(host); } };
    const drawer = make('section', null, 'air-emp-drawer');
    const dHead = make('div', null, 'air-emp-drawer-head');
    dHead.append(
      make('h3', isNew ? t('airEmpNew') : `${t('airEmpEdit')} · ${cur.name}`),
      btn('✕', () => { editing = null; paint(host); })
    );
    drawer.append(dHead);

    const form = make('form', null, 'air-emp-form');

    // 1. 名称与工作指令放在最前，保证极简新建体验和既有表单顺序。
    const fName = make('label', t('airEmpName'), 'air-emp-field');
    const iName = make('input'); iName.value = cur.name || ''; iName.required = true; fName.append(iName);
    const fPrompt = make('label', t('airEmpPrompt'), 'air-emp-field');
    const iPrompt = make('textarea'); iPrompt.rows = 3; iPrompt.value = cur.rolePrompt || ''; fPrompt.append(iPrompt);

    // 2. 新建时的岗位模板一键起手。
    const tplField = make('div', null, 'air-emp-field');
    if (isNew) {
      const tplHead = make('div', null, 'air-emp-field-head');
      tplHead.append(make('span', t('airEmpTemplatesTitle')), make('small', t('airEmpTemplatesHint')));
      const tplGrid = make('div', null, 'air-emp-tpl-grid');
      for (const tpl of ROLE_TEMPLATES) {
        const b = make('button', null, 'air-emp-tpl-btn');
        b.type = 'button';
        b.dataset.tpl = tpl.id;
        b.append(make('strong', `${tpl.avatar} ${tpl.label}`), make('small', tpl.desc));
        b.onclick = () => {
          activeTplId = tpl.id;
          if (!iName.value.trim()) iName.value = tpl.label;
          draftAvatar = tpl.avatar;
          iAv.value = tpl.avatar;
          iTitle.value = tpl.title;
          iDept.value = tpl.department;
          iPrompt.value = tpl.rolePrompt;
          syncEmojiBar();
          syncTemplates();
          sSp.value = 'auto';
          syncSkillSection();
          void requestSkillAdvisor({ force: true });
          contextRef?.notice?.(t('airEmpTplApplied', { name: tpl.label }));
        };
        tplGrid.append(b);
      }
      tplField.append(tplHead, tplGrid);
    }
    function syncTemplates() {
      for (const b of tplField.querySelectorAll?.('.air-emp-tpl-btn') || []) {
        b.className = `air-emp-tpl-btn${b.dataset?.tpl === activeTplId ? ' is-active' : ''}`;
      }
    }

    // 3. 头像点选 + 可自定义输入。
    const fAv = make('div', null, 'air-emp-field');
    fAv.append(make('span', t('airEmpAvatar')));
    const emojiBar = make('div', null, 'air-emp-emoji-bar');
    const iAv = make('input'); iAv.value = draftAvatar;
    function syncEmojiBar() {
      emojiBar.replaceChildren();
      for (const em of EMOJI_PRESETS) {
        const b = make('button', em, `air-emp-emoji-btn${draftAvatar === em ? ' is-active' : ''}`);
        b.type = 'button';
        b.onclick = () => { draftAvatar = em; iAv.value = em; syncEmojiBar(); };
        emojiBar.append(b);
      }
    }
    iAv.oninput = () => { draftAvatar = iAv.value.trim() || '👤'; syncEmojiBar(); };
    syncEmojiBar();
    fAv.append(emojiBar);

    // 4. 高级配置（默认折叠）：岗位信息 / 运行配置（对齐 MultiCCRunConfig）/ 技能权限。
    const options = make('details', null, 'air-emp-options');
    options.append(make('summary', t('airEmpMoreSettings')));
    const optionFields = make('div', null, 'air-emp-option-fields');

    const metaRow = make('div', null, 'air-emp-row2');
    const fTitle = make('label', t('airEmpTitle'), 'air-emp-field');
    const iTitle = make('input'); iTitle.value = cur.title || ''; fTitle.append(iTitle);
    const fDept = make('label', t('airEmpDept'), 'air-emp-field');
    const iDept = make('input'); iDept.value = cur.department || ''; fDept.append(iDept);
    const fAvInput = make('label', t('airEmpAvatar'), 'air-emp-field');
    fAvInput.append(iAv);
    metaRow.append(fTitle, fDept, fAvInput);

    // 运行配置摘要卡片：复用全局 MultiCCRunConfig，与新建任务/聊天 100% 对齐。
    const runtimeField = make('div', null, 'air-emp-field');
    runtimeField.append(make('span', t('airEmpRuntimeDefault')));
    const runtimeCard = make('div', null, 'air-emp-runtime-card');
    const runtimePill = make('span', '', 'air-emp-runtime-pill');
    const runtimeActs = make('div', null, 'air-emp-actions');
    runtimeCard.append(runtimePill, runtimeActs);
    runtimeField.append(runtimeCard, make('small', t('airEmpRuntimeHint')));

    function openRunConfigDialog() {
      if (!root.MultiCCRunConfig || typeof root.MultiCCRunConfig.open !== 'function') {
        contextRef?.notice?.(t('airEmpRuntimeUnavailable'));
        return;
      }
      const clis = Array.isArray(contextRef?.data?.clis) ? contextRef.data.clis : [];
      const isDefaultSmart = !draftRuntime.cli && !draftRuntime.providerSelection;
      const defaultCli = draftRuntime.cli || clis[0] || 'claude';
      const entry = {
        task: { title: iName.value.trim() || cur.name || t('airEmpNew') },
        configuration: isDefaultSmart ? {} : { ...draftRuntime, cli: defaultCli },
      };
      const openOpts = isDefaultSmart && root.MultiCCRunConfig.OFFICIAL_GLOBAL_SMART_PRESET_ID
        ? { defaultPresetId: root.MultiCCRunConfig.OFFICIAL_GLOBAL_SMART_PRESET_ID }
        : undefined;
      root.MultiCCRunConfig.open(entry, clis, nextRuntime => {
        const preserved = {};
        for (const key of ['unattendedDefault', 'unattendedMaxMinutes']) {
          if (draftRuntime[key] !== undefined) preserved[key] = draftRuntime[key];
        }
        draftRuntime = { ...preserved, ...(nextRuntime && typeof nextRuntime === 'object' ? nextRuntime : {}) };
        renderRuntimeCard();
        if (sSp.value === 'auto') scheduleAdvisor();
      }, openOpts);
    }

    function renderRuntimeCard() {
      const info = summarizeRuntime(draftRuntime);
      runtimePill.textContent = info.configured ? `⚙ ${info.text}` : info.text;
      runtimePill.className = `air-emp-runtime-pill${info.tone === 'auto' ? ' is-auto' : ''}`;
      runtimeActs.replaceChildren();
      if (info.configured) {
        runtimeActs.append(
          btn(t('airEmpRuntimeChange'), openRunConfigDialog),
          btn(t('airEmpRuntimeReset'), () => {
            const preserved = {};
            for (const key of ['unattendedDefault', 'unattendedMaxMinutes']) {
              if (draftRuntime[key] !== undefined) preserved[key] = draftRuntime[key];
            }
            draftRuntime = preserved;
            renderRuntimeCard();
            if (sSp.value === 'auto') scheduleAdvisor();
          })
        );
      } else {
        runtimeActs.append(btn(t('airEmpRuntimeChange'), openRunConfigDialog));
      }
    }
    renderRuntimeCard();

    // 技能权限：支持自动帮选（调用专属 Aux 顾问）/ 全部 / 白名单手动调整。
    const fSp = make('div', null, 'air-emp-field');
    const spHead = make('div', null, 'air-emp-field-head');
    spHead.append(make('span', t('airEmpSkillsPolicy')));
    const btnAutoSwitch = btn(`✨ ${t('airEmpSkillsAutoSwitch')}`, async () => {
      sSp.value = 'auto';
      syncSkillSection();
      await requestSkillAdvisor({ force: true });
    });
    spHead.append(btnAutoSwitch);
    const sSp = make('select');
    sSp.append(
      new Option(t('airEmpSkillsAuto'), 'auto'),
      new Option(t('airEmpSkillsAll'), 'all'),
      new Option(t('airEmpSkillsAllow'), 'allowlist')
    );
    sSp.value = isNew ? 'auto' : (cur.skillsPolicy || 'all');
    fSp.append(spHead, sSp);

    const skillDetails = make('div', null, 'air-emp-skill-box');
    const advisorPanel = make('div', null, 'air-emp-skill-box');
    const skillPickerWrap = make('div', null, 'air-emp-skill-box');
    const fSkills = make('label', t('airEmpAllowedSkills'), 'air-emp-field');
    const iSkills = make('input');
    iSkills.value = [...selectedSkills].join(', ');
    iSkills.oninput = () => {
      selectedSkills = new Set(parseCsv(iSkills.value));
      if (sSp.value === 'auto') {
        sSp.value = 'allowlist';
        syncSkillSection();
      }
    };
    fSkills.append(iSkills);
    skillDetails.append(advisorPanel, skillPickerWrap, fSkills, make('small', t('airEmpSkillsPolicyHint')));

    function hasRoleInput() {
      return Boolean(iName.value.trim() || iTitle.value.trim() || iDept.value.trim() || iPrompt.value.trim());
    }

    function advisorInputSig() {
      return [iName.value.trim(), iTitle.value.trim(), iDept.value.trim(), iPrompt.value.trim(), draftRuntime.cli || ''].join('\n');
    }

    function renderAdvisorPanel() {
      advisorPanel.replaceChildren();
      if (sSp.value === 'all') {
        advisorPanel.hidden = true;
        return;
      }
      if (advisorLoading) {
        advisorPanel.hidden = false;
        advisorPanel.append(make('div', t('airEmpSkillsAutoLoading'), 'air-emp-advisor-box'));
        return;
      }
      const items = Array.isArray(advisorResult?.recommended) ? advisorResult.recommended : [];
      if (items.length) {
        advisorPanel.hidden = false;
        const box = make('div', null, 'air-emp-advisor-box');
        const head = make('div', null, 'air-emp-advisor-head');
        head.append(make('span', advisorResult.summary || t('airEmpSkillsAutoMatched', { n: items.length })));
        const srcLabel = advisorResult.source === 'aux'
          ? t('airEmpSkillsAutoSourceAux')
          : t('airEmpSkillsAutoSourceLocal');
        head.append(make('span', srcLabel, 'air-emp-advisor-src'));
        box.append(head);
        const listNode = make('div', null, 'air-emp-advisor-list');
        for (const item of items) {
          const row = make('div', null, 'air-emp-advisor-item');
          const isCore = item.tier !== 'optional';
          row.append(make('span', isCore ? t('airEmpSkillsTierCore') : t('airEmpSkillsTierOptional'), `air-emp-tier-badge${isCore ? ' is-core' : ''}`));
          row.append(make('strong', item.name));
          const metaParts = [item.layer, ...(Array.isArray(item.providers) ? item.providers : [])].filter(Boolean);
          if (metaParts.length) row.append(make('span', metaParts.join(' · '), 'air-emp-advisor-meta'));
          if (item.reason) row.append(make('span', item.reason, 'air-emp-advisor-reason'));
          listNode.append(row);
        }
        box.append(listNode);
        advisorPanel.append(box);
        return;
      }
      if (sSp.value === 'auto' || advisorError) {
        advisorPanel.hidden = false;
        advisorPanel.append(make('div', t('airEmpSkillsAutoEmpty'), 'air-emp-auto-hint'));
        return;
      }
      advisorPanel.hidden = true;
    }

    async function requestSkillAdvisor({ force = false } = {}) {
      if (!contextRef || typeof contextRef.api !== 'function') return null;
      if (!hasRoleInput()) {
        advisorReqSeq += 1;
        advisorLoading = false;
        advisorError = '';
        advisorResult = null;
        lastAdvisorSig = '';
        if (sSp.value === 'auto') {
          selectedSkills.clear();
          iSkills.value = '';
        }
        renderAdvisorPanel();
        renderSkillPicker();
        return null;
      }
      const sig = advisorInputSig();
      if (!force && sig === lastAdvisorSig && advisorResult) {
        return advisorResult;
      }
      const seq = ++advisorReqSeq;
      advisorLoading = true;
      advisorError = '';
      renderAdvisorPanel();
      try {
        const res = await contextRef.api('/api/employees/skill-advisor', {
          name: iName.value.trim(),
          title: iTitle.value.trim(),
          department: iDept.value.trim(),
          rolePrompt: iPrompt.value.trim(),
          cli: draftRuntime.cli || '',
        }, 'POST');
        if (seq !== advisorReqSeq) return null;
        const rec = Array.isArray(res?.recommended) ? res.recommended.filter(item => item && item.name) : [];
        advisorResult = {
          recommended: rec,
          summary: typeof res?.summary === 'string' ? res.summary.trim() : '',
          source: res?.source === 'aux' ? 'aux' : 'local',
          cached: Boolean(res?.cached),
          totalInstalled: Number(res?.totalInstalled) || 0,
        };
        lastAdvisorSig = sig;
        advisorLoading = false;
        selectedSkills = new Set(rec.map(item => item.name));
        iSkills.value = [...selectedSkills].join(', ');
        renderAdvisorPanel();
        renderSkillPicker();
        return advisorResult;
      } catch (error) {
        if (seq !== advisorReqSeq) return null;
        advisorLoading = false;
        advisorError = error?.message || 'advisor_failed';
        advisorResult = null;
        lastAdvisorSig = '';
        if (sSp.value === 'auto') {
          selectedSkills.clear();
          iSkills.value = '';
        }
        renderAdvisorPanel();
        renderSkillPicker();
        return null;
      }
    }

    function scheduleAdvisor() {
      if (advisorTimer) { clearTimeout(advisorTimer); advisorTimer = null; }
      if (sSp.value !== 'auto') return;
      if (typeof setTimeout !== 'function') { void requestSkillAdvisor(); return; }
      advisorTimer = setTimeout(() => {
        advisorTimer = null;
        if (sSp.value === 'auto') void requestSkillAdvisor();
      }, 450);
    }

    for (const inputEl of [iName, iTitle, iDept, iPrompt]) {
      inputEl.oninput = () => { if (sSp.value === 'auto') scheduleAdvisor(); };
    }

    function switchToManualAllowlist() {
      if (advisorTimer) { clearTimeout(advisorTimer); advisorTimer = null; }
      if (sSp.value !== 'allowlist') {
        sSp.value = 'allowlist';
        syncSkillSection();
      }
    }

    function renderSkillPicker() {
      const list = Array.isArray(skillCatalog) ? skillCatalog : [];
      if (!list.length) {
        skillPickerWrap.hidden = true;
        fSkills.hidden = sSp.value !== 'allowlist';
        return;
      }
      skillPickerWrap.hidden = false;
      fSkills.hidden = true;
      const q = skillSearch.trim().toLowerCase();
      const extraNames = [...selectedSkills].filter(name => !list.some(sk => sk.name === name));
      const fullList = [...list, ...extraNames.map(name => ({ name, description: '' }))];
      const filtered = fullList.filter(sk => !q || sk.name.toLowerCase().includes(q) || (sk.description || '').toLowerCase().includes(q));
      const allVisibleSelected = filtered.length > 0 && filtered.every(sk => selectedSkills.has(sk.name));

      skillPickerWrap.replaceChildren();
      const head = make('div', null, 'air-emp-field-head');
      head.append(make('span', t('airEmpSkillsSelectedCount', { selected: selectedSkills.size, total: fullList.length })));
      const toolbar = make('div', null, 'air-emp-actions');
      const bAuto = btn(`✨ ${t('airEmpSkillsAutoPick')}`, async () => {
        await requestSkillAdvisor({ force: true });
      });
      const bAll = btn(q ? t('airEmpSkillsSelectFiltered', { n: filtered.length }) : t('airEmpSkillsSelectAll'), () => {
        for (const sk of filtered) selectedSkills.add(sk.name);
        iSkills.value = [...selectedSkills].join(', ');
        switchToManualAllowlist();
        renderSkillPicker();
      });
      bAll.disabled = allVisibleSelected || !filtered.length;
      const bClear = btn(t('airEmpSkillsClear'), () => {
        selectedSkills.clear();
        iSkills.value = '';
        switchToManualAllowlist();
        renderSkillPicker();
      });
      bClear.disabled = selectedSkills.size === 0;
      toolbar.append(bAuto, bAll, bClear);
      head.append(toolbar);
      skillPickerWrap.append(head);

      const qInput = make('input');
      qInput.type = 'search';
      qInput.placeholder = t('airEmpSkillsSearch');
      qInput.value = skillSearch;
      qInput.oninput = () => {
        skillSearch = qInput.value;
        renderSkillPicker();
        const nextInput = skillPickerWrap.querySelector?.('input');
        if (nextInput && typeof nextInput.focus === 'function') {
          nextInput.focus();
          if (typeof nextInput.setSelectionRange === 'function') {
            nextInput.setSelectionRange(nextInput.value.length, nextInput.value.length);
          }
        }
      };
      skillPickerWrap.append(qInput);

      const pills = make('div', null, 'air-emp-skill-pills');
      if (!filtered.length) {
        pills.append(make('small', t('airEmpSkillsNoMatch')));
      } else {
        for (const sk of filtered) {
          const pill = make('button', sk.name, `air-emp-skill-pill${selectedSkills.has(sk.name) ? ' is-selected' : ''}`);
          pill.type = 'button';
          if (sk.description) pill.title = sk.description;
          pill.onclick = () => {
            if (selectedSkills.has(sk.name)) selectedSkills.delete(sk.name);
            else selectedSkills.add(sk.name);
            iSkills.value = [...selectedSkills].join(', ');
            switchToManualAllowlist();
            renderSkillPicker();
          };
          pills.append(pill);
        }
      }
      skillPickerWrap.append(pills);
    }

    function syncSkillSection() {
      const showDetails = sSp.value === 'auto' || sSp.value === 'allowlist';
      skillDetails.hidden = !showDetails;
      btnAutoSwitch.hidden = sSp.value !== 'all';
      if (showDetails) {
        renderAdvisorPanel();
        renderSkillPicker();
      }
    }
    sSp.onchange = () => {
      syncSkillSection();
      if (sSp.value === 'auto' && hasRoleInput()) void requestSkillAdvisor();
    };
    syncSkillSection();
    void loadSkillCatalog().then(() => {
      if (!form.isConnected) return;
      syncSkillSection();
    });

    optionFields.append(metaRow, runtimeField, fSp, skillDetails);
    options.append(optionFields);

    const actions = make('div', null, 'air-emp-form-foot');
    const submit = make('button', t('airEmpSave'), 'primary'); submit.type = 'submit';
    actions.append(btn(t('airEmpCancel'), () => { if (advisorTimer) { clearTimeout(advisorTimer); advisorTimer = null; } editing = null; paint(host); }), submit);

    form.append(fName, fPrompt);
    if (isNew) form.append(tplField);
    form.append(fAv, options, actions);
    form.onsubmit = async ev => {
      ev.preventDefault();
      if (advisorTimer) { clearTimeout(advisorTimer); advisorTimer = null; }
      let finalPolicy = sSp.value;
      let allowed = [];
      if (finalPolicy === 'auto') {
        if (hasRoleInput() && (!advisorResult || advisorInputSig() !== lastAdvisorSig)) {
          await requestSkillAdvisor();
        }
        const recommendedNames = Array.isArray(advisorResult?.recommended)
          ? advisorResult.recommended.map(item => item.name).filter(Boolean)
          : [...selectedSkills];
        if (recommendedNames.length > 0) {
          finalPolicy = 'allowlist';
          allowed = recommendedNames;
        } else {
          finalPolicy = 'all';
          allowed = [];
        }
      } else if (finalPolicy === 'allowlist') {
        allowed = (Array.isArray(skillCatalog) && skillCatalog.length)
          ? [...selectedSkills]
          : parseCsv(iSkills.value);
      }
      const payload = {
        name: iName.value.trim(),
        avatar: iAv.value.trim() || '👤',
        title: iTitle.value.trim(),
        department: iDept.value.trim(),
        rolePrompt: iPrompt.value,
        skillsPolicy: finalPolicy,
        allowedSkills: allowed,
        runtime: sanitizeRuntime(draftRuntime),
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
    drawer.append(form);
    mask.append(drawer);
    return mask;
  }

  function renderDetail(host) {
    const emp = detailData?.employee;
    if (!emp) return make('p', t('airEmpLoadFail'), 'admin-empty');
    const wrap = make('div', null, 'air-emp');
    const bar = make('div', null, 'air-emp-bar');
    bar.append(btn(`← ${t('airEmpBack')}`, () => { detailVersion++; taskRequestVersion++; selectedId = null; detailData = null; taskPage = null; inlinePromptEditing = false; paint(host); }));
    const right = make('div', null, 'air-emp-actions');
    right.append(btn(t('airEmpEdit'), () => { editing = emp; paint(host); }, 'primary'));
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
    const meta = make('div', null, 'air-emp-head-meta');
    meta.append(make('div', emp.name, 'air-emp-name'), make('div', [emp.title, emp.department].filter(Boolean).join(' · ') || emp.id, 'air-emp-sub'));
    head.append(meta);
    profile.append(head);
    const chips = make('div', null, 'air-emp-chips');
    const rtInfo = summarizeRuntime(emp.runtime);
    chips.append(make('span', `⚙ ${t('airEmpRuntimeDefault')}: ${rtInfo.text}`, `air-emp-chip${rtInfo.tone === 'auto' ? ' is-auto' : ''}`));
    if (emp.skillsPolicy === 'allowlist') {
      const names = (emp.allowedSkills || []).join(', ');
      chips.append(make('span', `${t('airEmpSkillsAllow')}${names ? ` · ${names}` : ''}`, 'air-emp-chip'));
    } else {
      chips.append(make('span', t('airEmpSkillsSummaryAll'), 'air-emp-chip'));
    }
    profile.append(chips);
    wrap.append(profile);

    // 角色提示词原地展示与快速修改
    const promptPanel = make('section', null, 'air-emp-panel');
    const promptHead = make('div', null, 'air-emp-panel-head');
    promptHead.append(make('h3', t('airEmpPrompt')));
    if (!inlinePromptEditing) {
      promptHead.append(btn(t('airEmpPromptQuickEdit'), () => { inlinePromptEditing = true; paint(host); }));
    }
    promptPanel.append(promptHead);
    if (inlinePromptEditing) {
      const ta = make('textarea');
      ta.rows = 4;
      ta.value = emp.rolePrompt || '';
      const pActs = make('div', null, 'air-emp-actions');
      pActs.append(
        btn(t('airEmpPromptSave'), async () => {
          await contextRef.api(`/api/employees/${encodeURIComponent(emp.id)}`, {
            name: emp.name,
            avatar: emp.avatar || '👤',
            title: emp.title || '',
            department: emp.department || '',
            rolePrompt: ta.value,
            skillsPolicy: emp.skillsPolicy || 'all',
            allowedSkills: Array.isArray(emp.allowedSkills) ? emp.allowedSkills : [],
            runtime: sanitizeRuntime(emp.runtime),
            expectedVersion: emp.version,
          }, 'PATCH');
          inlinePromptEditing = false;
          contextRef.notice?.(t('airEmpSaved'));
          await loadList(contextRef);
          await loadDetail(emp.id);
        }, 'primary'),
        btn(t('airEmpCancel'), () => { inlinePromptEditing = false; paint(host); })
      );
      promptPanel.append(ta, pActs);
    } else {
      promptPanel.append(make('div', emp.rolePrompt || t('airEmpPromptEmpty'), 'air-emp-prompt-body'));
    }
    wrap.append(promptPanel);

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

  function renderListView(host) {
    const wrap = make('div', null, 'air-emp');
    const bar = make('div', null, 'air-emp-bar');
    const left = make('div', null, 'air-emp-bar-left');
    const search = make('input', null, 'air-emp-search');
    search.type = 'search';
    search.placeholder = t('airEmpSearchPlaceholder');
    search.value = searchQuery;
    search.oninput = () => {
      searchQuery = search.value;
      paint(host);
      const nextSearch = host.querySelector?.('.air-emp-search');
      if (nextSearch && typeof nextSearch.focus === 'function') {
        nextSearch.focus();
        if (typeof nextSearch.setSelectionRange === 'function') {
          nextSearch.setSelectionRange(nextSearch.value.length, nextSearch.value.length);
        }
      }
    };
    const archLabel = make('label', null, 'air-emp-actions');
    const chk = make('input'); chk.type = 'checkbox'; chk.checked = includeArchived; chk.style.width = 'auto';
    chk.onchange = () => { includeArchived = chk.checked; void loadList(contextRef); };
    archLabel.append(chk, make('span', t('airEmpShowArchived')));
    left.append(search, archLabel);
    bar.append(left, btn(`＋ ${t('airEmpNew')}`, () => { editing = 'new'; paint(host); }, 'primary'));
    wrap.append(bar);

    const allList = employees || [];
    if (!allList.length) {
      wrap.append(make('p', t('airEmpEmpty'), 'admin-empty'));
      return wrap;
    }
    const q = searchQuery.trim().toLowerCase();
    const list = q
      ? allList.filter(emp => [emp.name, emp.title, emp.department, emp.rolePrompt].join(' ').toLowerCase().includes(q))
      : allList;
    if (!list.length) {
      wrap.append(make('p', t('airEmpNoMatch'), 'admin-empty'));
      return wrap;
    }
    const grid = make('div', null, 'air-emp-grid');
    for (const emp of list) {
      const card = make('div', null, `air-emp-card${emp.archivedAt ? ' is-archived' : ''}`);
      card.onclick = () => void loadDetail(emp.id);
      const head = make('div', null, 'air-emp-head');
      head.append(make('div', emp.avatar || '👤', 'air-emp-av'));
      const copy = make('div', null, 'air-emp-head-meta');
      copy.append(make('div', emp.name, 'air-emp-name'), make('div', [emp.title, emp.department].filter(Boolean).join(' · ') || emp.id, 'air-emp-sub'));
      head.append(copy, btn(`✎ ${t('airEmpQuickEdit')}`, event => {
        event.stopPropagation();
        editing = emp;
        paint(host);
      }));
      card.append(head);
      if (emp.rolePrompt) {
        card.append(make('div', emp.rolePrompt, 'air-emp-prompt-preview'));
      }
      const chips = make('div', null, 'air-emp-chips');
      const rtInfo = summarizeRuntime(emp.runtime);
      if (rtInfo.configured) {
        chips.append(make('span', `⚙ ${rtInfo.text}`, `air-emp-chip${rtInfo.tone === 'auto' ? ' is-auto' : ''}`));
      }
      const count = taskCounts[emp.id];
      const countLabel = count?.error !== undefined ? t('airAdminLoadFailed', { message: count.error })
        : count ? String(count.total) : t('loading');
      chips.append(make('span', `${t('airEmpTasksTitle')} ${countLabel}`, 'air-emp-chip'));
      if (count?.error !== undefined) chips.append(btn(t('retry'), event => { event.stopPropagation(); return loadList(contextRef); }));
      if (emp.skillsPolicy === 'allowlist') {
        chips.append(make('span', t('airEmpSkillsSummaryAllow', { n: (emp.allowedSkills || []).length }), 'air-emp-chip'));
      }
      if (pendingMap[emp.id]) {
        chips.append(make('span', `💡 ${pendingMap[emp.id]}`, 'air-emp-chip is-pending'));
      }
      const held = activeLeases.filter(l => l.employeeId === emp.id).length;
      if (held) chips.append(make('span', `🔒 ${held}`, 'air-emp-chip is-lock'));
      card.append(chips);
      grid.append(card);
    }
    wrap.append(grid);
    return wrap;
  }

  function paint(host) {
    if (!host || contextRef?.isActive?.() === false) return;
    host.replaceChildren(ensureStyle());
    const rootBox = make('div', null, 'air-emp');
    if (selectedId && detailData) {
      rootBox.append(renderDetail(host));
    } else {
      rootBox.append(renderListView(host));
    }
    if (editing) {
      rootBox.append(renderForm(host, editing));
    }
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
