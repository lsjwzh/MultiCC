'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

test('管理页更新员工列表后，旧的异步列表响应不能覆盖新缓存', async () => {
  let resolveFetch;
  const request = new Promise(resolve => { resolveFetch = resolve; });
  const aux = { append() {}, insertAdjacentElement() {} };
  const document = {
    readyState: 'complete',
    querySelector: () => aux,
    getElementById: () => null,
    createElement: () => ({ style: {}, children: [], setAttribute() {}, replaceChildren() { this.children = []; }, append(option) { this.children.push(option); } }),
  };
  const window = { document, addEventListener() {} };
  class Option { constructor(text, value) { this.text = text; this.value = value; } }
  const fetch = () => request;
  const t = key => key;
  const source = fs.readFileSync(path.join(__dirname, '../public/air-employee-picker.js'), 'utf8');
  vm.runInNewContext(source, { window, document, fetch, Option, t });
  window.MultiCCAirEmployeePicker.setCache([{ id: 'new', name: '新员工' }]);
  resolveFetch({ ok: true, json: async () => ({ employees: [{ id: 'old', name: '旧员工' }] }) });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(window.MultiCCAirEmployeePicker.list()[0].id, 'new');
});

test('员工任务读取服务端总数并分页，过期响应不能覆盖另一名员工', async () => {
  class Element {
    constructor(tag) { this.tagName = tag; this.children = []; this.style = {}; this.hidden = false; this.disabled = false; this._text = ''; }
    get options() { return this.children; }
    set textContent(v) { this._text = String(v); this.children = []; }
    get textContent() { return this._text + this.children.map(child => child.textContent || '').join(''); }
    append(...nodes) { this.children.push(...nodes); }
    replaceChildren(...nodes) { this.children = nodes; }
    setAttribute() {}
    querySelector(selector) {
      const cls = selector.startsWith('.') ? selector.slice(1) : null;
      return this.children.flatMap(child => [child, ...(child.querySelectorAll?.(selector) || [])])
        .find(child => cls && child.className?.split(' ').includes(cls)) || null;
    }
    querySelectorAll(selector) {
      const cls = selector.startsWith('.') ? selector.slice(1) : null;
      return this.children.flatMap(child => [child, ...(child.querySelectorAll?.(selector) || [])])
        .filter(child => cls && child.className?.split(' ').includes(cls));
    }
  }
  const host = new Element('main');
  const document = { createElement: tag => new Element(tag), getElementById: () => host };
  let confirmResult = false, confirmations = 0;
  const window = { document, confirm: () => { confirmations++; return confirmResult; } };
  const t = (key, params) => `${key}${params ? JSON.stringify(params) : ''}`;
  const requests = [], nav = [], updates = [];
  let resolveOldPage, failTwo = true, failFirstCount = true;
  const api = async (path, payload, method) => {
    requests.push(path);
    if (method === 'PATCH') { updates.push(payload); return { ok:true }; }
    const url = new URL(path, 'http://test');
    if (url.pathname === '/api/employees') return { employees: [{id:'one',name:'员工一'}, {id:'two',name:'员工二'}] };
    if (url.pathname.endsWith('/locks/release')) return { ok:true };
    if (url.pathname.startsWith('/api/employees/')) return {
      employee: { id:url.pathname.split('/').pop(), name:'详情', version:3, secretsPolicy:'allowlist',
        allowedSecrets:['EXAMPLE_KEY'], resourceLocks:[{key:'vmos:test',holdOnWaiting:true,ttlMinutes:20}] },
      memory: { entries:[] }, suggestions:[],
      activeLeases:[{resourceKey:'vmos:test',taskId:'task-1',migrationProtected:true}],
    };
    const id = url.searchParams.get('assignee'), page = Number(url.searchParams.get('page'));
    if (url.searchParams.get('status') === 'recent') {
      if (id === 'one' && failFirstCount) { failFirstCount = false; throw new Error('count unavailable'); }
      return { total: id === 'one' ? 41 : 3, page:1, pages:1, tasks:[] };
    }
    if (id === 'one' && page === 2) return new Promise(resolve => { resolveOldPage = resolve; });
    if (id === 'two' && failTwo) { failTwo = false; throw new Error('page unavailable'); }
    return { total:id === 'one' ? 41 : 3, page:1, pages:id === 'one' ? 3 : 1,
      tasks:[{id:`${id}-task`,title:`${id}-task`,dirId:'d'}] };
  };
  const source = fs.readFileSync(path.join(__dirname, '../public/air-employees.js'), 'utf8');
  const Option = class extends Element { constructor(text, value) { super('option'); this.textContent = text; this.value = value; } };
  vm.runInNewContext(source, { window, document, t, URLSearchParams, Option });
  const all = node => [node, ...node.children.flatMap(all)];
  const click = async node => { assert.ok(node); await node.onclick({ stopPropagation() {} }); };
  const tick = () => new Promise(resolve => setImmediate(resolve));
  const context = { api, data:{tasks:[], cursor:'g:1'}, isActive:() => true, navigate:(...args) => nav.push(args) };
  window.MultiCCAirEmployees.render(host, context);
  await tick(); await tick();
  let cards = all(host).filter(node => node.className?.includes('air-emp-card'));
  assert.match(cards[0].textContent, /count unavailable/);
  await click(all(cards[0]).find(node => node._text === 'retry')); await tick(); await tick();
  cards = all(host).filter(node => node.className?.includes('air-emp-card'));
  assert.match(cards[0].textContent, /airEmpTasksTitle 41/);
  assert.match(cards[1].textContent, /airEmpTasksTitle 3/);
  await click(cards[0]); await tick();
  assert.match(host.textContent, /one-task/);
  assert.match(host.textContent, /airEmpTasksTitle \(41\)/);
  const next = all(host).find(node => node._text === 'airTaskPageNext');
  const pending = next.onclick({ stopPropagation() {} }); await tick();
  assert.match(host.textContent, /loading/);
  await click(all(host).find(node => node._text.startsWith('← airEmpBack'))); await tick();
  cards = all(host).filter(node => node.className?.includes('air-emp-card'));
  await click(cards[1]); await tick();
  assert.match(host.textContent, /page unavailable/);
  await click(all(host).find(node => node._text === 'retry')); await tick();
  resolveOldPage({ total:41, page:2, pages:3, tasks:[{id:'stale',title:'stale',dirId:'d'}] });
  await pending; await tick();
  assert.match(host.textContent, /two-task/); assert.doesNotMatch(host.textContent, /stale/);
  await click(all(host).find(node => node.className === 'air-emp-item' && node.textContent.includes('two-task')));
  assert.deepEqual(nav, [['d', 'two-task']]);
  assert.ok(requests.some(path => path.includes('assignee=one') && path.includes('page=2')));
  assert.match(host.textContent, /airEmpLegacyLockWarning/);
  await click(all(host).find(node => node._text === 'airEmpLockRelease'));
  assert.equal(confirmations, 1); assert.ok(!requests.some(path => path.endsWith('/locks/release')));
  confirmResult = true;
  await click(all(host).find(node => node._text === 'airEmpLockRelease'));
  assert.ok(requests.some(path => path === '/api/employees/two/locks/release'));
  const before = requests.filter(path => path.includes('/api/air/page')).length;
  context.data.cursor = 'g:2';
  window.MultiCCAirEmployees.render(host, context); await tick(); await tick();
  assert.ok(requests.filter(path => path.includes('/api/air/page')).length >= before + 3,
    '实时摘要变化后重取两名员工计数和当前员工任务');
  await click(all(host).find(node => node._text === 'airEmpEdit'));
  const form = all(host).find(node => node.className === 'air-emp-form');
  assert.doesNotMatch(form.textContent, /airEmpSecrets|airEmpAllowedSecrets|airEmpResourceLocks|vmos:test/);
  const options = form.children.find(node => node.tagName === 'details');
  assert.match(options.textContent, /airEmpMoreSettings/);
  assert.ok(!options.open);
  assert.deepEqual(form.children.slice(0, 2).map(node => node._text), ['airEmpName', 'airEmpPrompt']);
  const skillPreference = all(options).find(node => node.tagName === 'select');
  const skillInputGroup = all(options).find(node => node.hidden && node.textContent.includes('airEmpAllowedSkills'));
  assert.ok(skillInputGroup);
  skillPreference.value = 'allowlist';
  skillPreference.onchange();
  assert.equal(skillInputGroup.hidden, false);
  skillPreference.value = 'all';
  skillPreference.onchange();
  assert.equal(skillInputGroup.hidden, true);
  const nameInput = all(form).find(node => node.tagName === 'input');
  nameInput.value = '未保存的修改';
  context.data.cursor = 'g:3';
  window.MultiCCAirEmployees.render(host, context); await tick(); await tick();
  assert.equal(all(host).find(node => node.className === 'air-emp-form'), form);
  assert.equal(nameInput.value, '未保存的修改');
  await form.onsubmit({ preventDefault() {} });
  assert.equal(updates.length, 1);
  assert.equal(updates[0].expectedVersion, 3);
  assert.equal('secretsPolicy' in updates[0], false);
  assert.equal('allowedSecrets' in updates[0], false);
  assert.equal('resourceLocks' in updates[0], false);
});

test('任务页头虚拟员工徽章支持为已有任务指派和切换员工', async () => {
  class Element {
    constructor(tag) {
      this.tagName = tag; this.children = []; this.style = {}; this.hidden = false;
      this.disabled = false; this._text = ''; this.isConnected = false; this._listeners = {};
    }
    set textContent(v) { this._text = String(v); this.children = []; }
    get textContent() { return this._text + this.children.map(c => c.textContent || '').join(''); }
    append(...nodes) { for (const n of nodes) { n.isConnected = true; this.children.push(n); } }
    replaceChildren(...nodes) { this.children = []; this.append(...nodes); }
    setAttribute() {}
    addEventListener(ev, fn) { this._listeners[ev] = fn; }
    showModal() { this.open = true; }
    close() { this.open = false; this._listeners.close?.(); }
    remove() { this.isConnected = false; }
  }
  const body = new Element('body');
  const document = { body, createElement: tag => new Element(tag), getElementById: () => null };
  const window = { document };
  const Option = class extends Element { constructor(text, value) { super('option'); this.textContent = text; this.value = value; } };
  const t = key => key;
  const source = fs.readFileSync(path.join(__dirname, '../public/air-employees.js'), 'utf8');
  vm.runInNewContext(source, { window, document, t, URLSearchParams, Option });

  const calls = [];
  let assignedCount = 0;
  const api = async (url, payload) => {
    calls.push({ url, payload });
    if (url === '/api/employees') return { employees: [{ id: 'emp_main', name: 'Multicc主程序员', avatar: '👨‍💻' }] };
    return { ok: true };
  };
  const badge = new Element('button');
  window.MultiCCAirEmployees.renderTaskBadge(
    badge,
    { id: 'tsk_1', assigneeEmployeeId: null },
    () => {},
    { api, canAssign: true, onAssigned: () => { assignedCount++; } }
  );
  assert.equal(badge.hidden, false);
  assert.match(badge.textContent, /airEmpAssignBtn/);
  badge.onclick();
  await new Promise(resolve => setImmediate(resolve));
  const dialog = body.children[0];
  assert.ok(dialog && dialog.open);
  const form = dialog.children[0];
  const select = form.children.find(n => n.tagName === 'select');
  assert.equal(select.disabled, false);
  select.value = 'emp_main';
  await form.onsubmit({ preventDefault() {} });
  assert.equal(dialog.open, false);
  assert.equal(assignedCount, 1);
  assert.equal(calls.at(-1).url, '/api/air/tasks/tsk_1/employee');
  assert.equal(calls.at(-1).payload.assigneeEmployeeId, 'emp_main');
});

test('员工抽屉默认全局智能、复用 MultiCCRunConfig、接入 Aux 技能顾问及详情页原地修改指令', async () => {
  class Element {
    constructor(tag) {
      this.tagName = tag; this.children = []; this.style = {}; this.hidden = false;
      this.disabled = false; this._text = ''; this.isConnected = false; this.dataset = {};
      this.value = ''; this.type = '';
    }
    get options() { return this.children; }
    set textContent(v) { this._text = String(v); this.children = []; }
    get textContent() { return this._text + this.children.map(c => c.textContent || '').join(''); }
    append(...nodes) { for (const n of nodes) { n.isConnected = true; this.children.push(n); } }
    replaceChildren(...nodes) { this.children = []; this.append(...nodes); }
    setAttribute() {}
    querySelector(selector) {
      const cls = selector.startsWith('.') ? selector.slice(1) : null;
      return this.children.flatMap(child => [child, ...(child.querySelectorAll?.(selector) || [])])
        .find(child => cls ? child.className?.split(' ').includes(cls) : child.tagName === selector) || null;
    }
    querySelectorAll(selector) {
      const cls = selector.startsWith('.') ? selector.slice(1) : null;
      return this.children.flatMap(child => [child, ...(child.querySelectorAll?.(selector) || [])])
        .filter(child => cls ? child.className?.split(' ').includes(cls) : child.tagName === selector);
    }
  }
  const host = new Element('main');
  host.isConnected = true;
  const document = { createElement: tag => new Element(tag), getElementById: () => host };
  const runConfigCalls = [];
  const advisorCalls = [];
  let advisorMode = 'ok';
  const window = {
    document,
    MultiCCRunConfig: {
      OFFICIAL_GLOBAL_SMART_PRESET_ID: 'official:global-smart',
      open(entry, clis, onSaved, options) {
        runConfigCalls.push({ entry, clis, options });
        onSaved({
          cli: 'claude',
          provider: 'anthropic-official',
          providerName: 'Anthropic 官方',
          providerSelection: { mode: 'auto', candidates: [{ cli: 'claude', providerId: 'anthropic-official', enabled: true }] },
          model: 'claude-sonnet-4-6',
          effort: 'high',
        });
      },
      pillModel({ current }) {
        return current?.providerSelection?.mode === 'auto'
          ? { tone: 'auto', mark: '⚡', text: '智能切换 · 1 条' }
          : { tone: 'fixed', mark: 'CL', text: 'Claude' };
      },
      pillText(view) { return view.text; },
    },
  };
  const t = (key, params) => key + (params ? JSON.stringify(params) : '');
  const patches = [];
  const posts = [];
  const empRecord = {
    id: 'emp_fe', name: '林栖', avatar: '🎨', title: '前端工程师', department: '产品研发',
    rolePrompt: '负责前端交互与页面体验', skillsPolicy: 'all', allowedSkills: [],
    runtime: { unattendedDefault: true }, version: 5,
  };
  const api = async (urlPath, payload, method) => {
    if (urlPath === '/api/employees/skill-advisor' && method === 'POST') {
      advisorCalls.push(payload);
      if (advisorMode === 'error') throw new Error('aux unavailable');
      if (advisorMode === 'empty') {
        return { ok: true, source: 'local', cached: false, totalInstalled: 4, recommended: [], summary: '' };
      }
      return {
        ok: true,
        source: 'aux',
        cached: false,
        totalInstalled: 4,
        summary: '已为前端岗位精选 2 项核心技能',
        recommended: [
          { name: 'multicc-artifact', tier: 'core', reason: '发布交互页面预览', layer: 'bundled', providers: ['claude'] },
          { name: 'dogfood', tier: 'optional', reason: '走查前端体验细节', layer: 'user', providers: ['claude', 'codex'] },
        ],
      };
    }
    if (urlPath === '/api/employees' && method === 'POST') {
      posts.push(payload);
      return { ok: true, employee: { id: 'emp_new_1', ...payload, version: 1 } };
    }
    if (method === 'PATCH') { patches.push({ urlPath, payload }); empRecord.version += 1; Object.assign(empRecord, payload); return { ok: true }; }
    if (urlPath === '/api/agent-resources/skills') {
      return {
        skills: [
          { name: 'multicc-artifact', description: '发布临时网页 Demo 预览' },
          { name: 'multicc-browser', description: '浏览器自动化与页面交互验证' },
          { name: 'dogfood', description: '前端体验自测走查' },
          { name: 'multicc-release', description: 'Rust 发版与构建检查' },
        ],
      };
    }
    if (urlPath === '/api/employees') return { employees: [empRecord] };
    if (urlPath === '/api/employees/emp_fe') return { employee: empRecord, memory: { entries: [] }, suggestions: [], activeLeases: [] };
    if (urlPath === '/api/employees/emp_new_1') return { employee: { id: 'emp_new_1', name: '新员工', skillsPolicy: 'all', allowedSkills: [], runtime: {}, version: 1 }, memory: { entries: [] }, suggestions: [], activeLeases: [] };
    if (urlPath.startsWith('/api/air/page')) return { total: 0, page: 1, pages: 1, tasks: [] };
    return { ok: true };
  };
  const source = fs.readFileSync(path.join(__dirname, '../public/air-employees.js'), 'utf8');
  const Option = class extends Element { constructor(text, value) { super('option'); this.textContent = text; this.value = value; } };
  vm.runInNewContext(source, { window, document, t, URLSearchParams, Option });
  const all = node => [node, ...node.children.flatMap(all)];
  const click = async node => { assert.ok(node); await node.onclick({ stopPropagation() {} }); };
  const tick = () => new Promise(resolve => setImmediate(resolve));
  const context = { api, data: { clis: ['claude', 'codex'], cursor: 'g:1' }, isActive: () => true };

  window.MultiCCAirEmployees.render(host, context);
  await tick(); await tick();

  // 卡片直接点编辑滑出抽屉
  await click(all(host).find(n => n._text.includes('airEmpQuickEdit')));
  await tick(); await tick();

  // 1. 默认显示 ⚡ 全局智能，打开 MultiCCRunConfig 传入 defaultPresetId，保存后保留 unattendedDefault
  assert.ok(host.textContent.includes('⚡ runConfigOfficialGlobalSmart'));
  await click(all(host).find(n => n._text === 'airEmpRuntimeChange'));
  assert.equal(runConfigCalls.length, 1);
  assert.deepEqual({ ...runConfigCalls[0].entry.configuration }, {});
  assert.equal(runConfigCalls[0].options?.defaultPresetId, 'official:global-smart');
  assert.ok(host.textContent.includes('智能切换 · 1 条'));

  // 2. 技能自动帮选调用 /api/employees/skill-advisor 并展示理由与来源；手动全选/清空切换为 allowlist
  await click(all(host).find(n => n._text.includes('airEmpSkillsAutoSwitch')));
  await tick(); await tick();
  assert.ok(advisorCalls.length >= 1);
  assert.ok(host.textContent.includes('已为前端岗位精选 2 项核心技能'));
  assert.ok(host.textContent.includes('发布交互页面预览'));
  assert.ok(host.textContent.includes('airEmpSkillsAutoSourceAux'));
  const policySelect = all(host).find(n => n.tagName === 'select');
  assert.equal(policySelect.value, 'auto');

  await click(all(host).find(n => n._text === 'airEmpSkillsSelectAll'));
  assert.equal(policySelect.value, 'allowlist');
  assert.ok(host.textContent.includes('airEmpSkillsSelectedCount{"selected":4,"total":4}'));
  await click(all(host).find(n => n._text === 'airEmpSkillsClear'));
  assert.equal(policySelect.value, 'allowlist');
  assert.ok(host.textContent.includes('airEmpSkillsSelectedCount{"selected":0,"total":4}'));
  await click(all(host).find(n => n._text.includes('airEmpSkillsAutoPick')));
  await tick(); await tick();

  const form = all(host).find(n => n.className === 'air-emp-form');
  await form.onsubmit({ preventDefault() {} });
  await tick(); await tick();
  assert.equal(patches.length, 1);
  assert.equal(patches[0].payload.runtime.cli, 'claude');
  assert.equal(patches[0].payload.runtime.providerSelection.mode, 'auto');
  assert.equal(patches[0].payload.runtime.unattendedDefault, true);
  assert.equal('providerName' in patches[0].payload.runtime, false);
  assert.equal(patches[0].payload.skillsPolicy, 'allowlist');
  assert.deepEqual([...patches[0].payload.allowedSkills], ['multicc-artifact', 'dogfood']);

  // 3. 详情页原地编辑角色提示词
  await click(all(host).find(n => n._text === 'airEmpPromptQuickEdit'));
  const ta = all(host).find(n => n.tagName === 'textarea');
  assert.ok(ta);
  ta.value = '更新后的工作指令';
  await click(all(host).find(n => n._text === 'airEmpPromptSave'));
  await tick(); await tick();
  assert.equal(patches.length, 2);
  assert.equal(patches[1].payload.rolePrompt, '更新后的工作指令');
  assert.equal(patches[1].payload.expectedVersion, 6);

  // 4. 返回列表新建员工：默认选中 auto，advisor 返回空或报错时安全回退为 skillsPolicy: all
  await click(all(host).find(n => n._text.includes('airEmpBack')));
  await tick();
  await click(all(host).find(n => n._text.includes('airEmpNew')));
  await tick(); await tick();
  const newSelect = all(host).find(n => n.tagName === 'select');
  assert.equal(newSelect.value, 'auto');
  const newForm = all(host).find(n => n.className === 'air-emp-form');
  const nameInput = all(newForm).find(n => n.tagName === 'input');
  nameInput.value = '通用助手';
  advisorMode = 'empty';
  await newForm.onsubmit({ preventDefault() {} });
  await tick(); await tick();
  assert.equal(posts.length, 1);
  assert.equal(posts[0].skillsPolicy, 'all');
  assert.deepEqual([...posts[0].allowedSkills], []);
  assert.deepEqual({ ...posts[0].runtime }, {});
});
