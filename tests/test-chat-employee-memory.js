'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

class Element {
  constructor(tag) { this.tagName = tag; this.dataset = {}; this.children = []; this.listeners = {}; }
  append(...children) { for (const child of children) { child.parent = this; this.children.push(child); } }
  remove() { if (this.parent) this.parent.children = this.parent.children.filter(child => child !== this); }
  setAttribute() {}
  addEventListener(name, callback) { this.listeners[name] = callback; }
  matches(selector) { return selector === '.msg.assistant[data-msg-id][data-raw-text]' && this.tagName === 'message'; }
  querySelector(selector) { return selector === '.msg-employee-memory' ? this.children.find(child => child.className === 'msg-employee-memory') : null; }
  querySelectorAll(selector) {
    if (selector === '.msg-employee-memory') return this.children.flatMap(child => child.children.filter(node => node.className === 'msg-employee-memory'));
    if (selector === '.msg.assistant[data-msg-id]') return this.children.filter(child => child.tagName === 'message');
    return [];
  }
  showModal() { this.open = true; }
  close() { this.open = false; this.listeners.close?.(); }
}

function fixture() {
  const body = new Element('body');
  const messagesEl = new Element('messages');
  const message = new Element('message');
  message.dataset = { msgId: 'm1', rawText: '经验内容' };
  messagesEl.append(message);
  const document = { body, createElement: tag => new Element(tag) };
  const window = {};
  const source = fs.readFileSync(path.join(__dirname, '../public/chat-employee-memory.js'), 'utf8');
  vm.runInNewContext(source, { window, document });
  return { body, messagesEl, message, module: window.MultiCCChatEmployeeMemory };
}

test('切换到同一员工的另一会话后，旧对话框不能写入，新按钮写入当前会话', async () => {
  const { body, messagesEl, message, module } = fixture();
  const writes = [];
  const config = sessionId => ({ sessionId, messagesEl, translate: key => key, save: async content => writes.push([sessionId, content]), notify: () => {} });
  module.sync('emp_1', config('session_a'));
  message.querySelector('.msg-employee-memory').onclick();
  const oldDialog = body.children[0];
  module.sync('emp_1', config('session_b'));
  await oldDialog.children[0].onsubmit({ preventDefault() {} });
  assert.deepEqual(writes, []);
  message.querySelector('.msg-employee-memory').onclick();
  const newDialog = body.children[1];
  await newDialog.children[0].onsubmit({ preventDefault() {} });
  assert.deepEqual(writes, [['session_b', '经验内容']]);
  module.sync(null, config('session_b'));
  assert.equal(message.querySelector('.msg-employee-memory'), undefined);
});
