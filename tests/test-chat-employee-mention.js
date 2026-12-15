'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');

function mount(getEmployees) {
  class Element {
    constructor(tag) { this.tagName = tag; this.children = []; this.style = {}; this.listeners = {}; this.attributes = {}; this.value = ''; this.selectionStart = this.selectionEnd = 0; this.hidden = false; }
    setAttribute(key, value) { this.attributes[key] = value; }
    addEventListener(type, callback) { (this.listeners[type] ||= []).push(callback); }
    dispatchEvent(event) { event.target ||= this; for (const callback of this.listeners[event.type] || []) callback(event); }
    appendChild(child) { this.children.push(child); }
    replaceChildren(...children) { this.children = children; }
    contains(target) { return this === target || this.children.some(child => child.contains(target)); }
    querySelectorAll() { return this.children.filter(child => child.tagName === 'button' && !child.disabled); }
    getBoundingClientRect() { return { left: 10, width: 300, top: 500 }; }
    setRangeText(value, start, end) { this.value = this.value.slice(0, start) + value + this.value.slice(end); this.selectionStart = this.selectionEnd = start + value.length; }
    focus() {}
    click() { this.dispatchEvent({ type: 'click' }); }
    scrollIntoView() {}
  }
  const input = new Element('textarea');
  const bar = new Element('div');
  const body = new Element('body');
  const doc = { body, createElement: tag => new Element(tag), getElementById: id => id === 'input' ? input : bar, addEventListener() {} };
  const window = { document: doc, MultiCCApi: { json: getEmployees }, innerWidth: 400, innerHeight: 700, addEventListener() {}, setTimeout };
  const source = fs.readFileSync(require.resolve('../public/chat-employee-mention.js'), 'utf8');
  vm.runInNewContext(source, { window, Event: class { constructor(type) { this.type = type; } } });
  return { input, panel: body.children[0] };
}
const tick = () => new Promise(resolve => setImmediate(resolve));

test('候选插入包含空格的完整姓名，归档和重名员工不可误选', async () => {
  const { input, panel } = mount(async () => ({ employees: [
    { name: '程序 员' }, { name: '程序员' }, { name: '程序员' }, { name: '程序顾问', archivedAt: 'now' },
  ] }));
  input.value = '比如@程序'; input.selectionStart = input.selectionEnd = input.value.length;
  input.dispatchEvent({ type: 'input' }); await tick();
  assert.equal(panel.hidden, false);
  const options = panel.children.filter(item => item.tagName === 'button');
  assert.equal(options.length, 3);
  assert.equal(options[0].disabled, false);
  assert.equal(options[1].disabled, true);
  assert.equal(options[2].disabled, true);
  options[0].click();
  assert.equal(input.value, '比如@程序 员 ');
  assert.equal(panel.hidden, true);
});

test('输入光标离开提及时，迟到的员工列表不会重新打开候选', async () => {
  let resolve;
  const { input, panel } = mount(() => new Promise(r => { resolve = r; }));
  input.value = '@程'; input.selectionStart = input.selectionEnd = input.value.length;
  input.dispatchEvent({ type: 'input' });
  input.value = 'hello'; input.selectionStart = input.selectionEnd = 5;
  input.dispatchEvent({ type: 'input' });
  resolve({ employees: [{ name: '程序员' }] }); await tick();
  assert.equal(panel.hidden, true);
});
