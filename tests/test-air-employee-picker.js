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
