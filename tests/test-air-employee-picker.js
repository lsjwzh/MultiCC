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
