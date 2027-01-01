'use strict';

const assert = require('assert');
const test = require('node:test');
const helper = require('../public/chat-auto-commit-help.js');

function fakeDocument() {
  return {
    createElement() {
      const listeners = {};
      return {
        type: '', className: '', textContent: '', title: '', style: { cssText: '' },
        addEventListener(name, fn) { listeners[name] = fn; },
        click() { listeners.click?.(); },
      };
    },
  };
}

test('recognizes only blocked base-worktree warnings', () => {
  assert.equal(helper.isBlockedMessage('⚠️ 自动提交未合并：主仓库（main）工作区有未提交改动'), true);
  assert.equal(helper.isBlockedMessage('⚠️ 自动提交未合并：主仓库当前没有切在 main 分支上'), false);
  assert.equal(helper.isBlockedMessage('⚠️ 自动提交未合并：工作区正被其他 git 操作占用'), false);
  assert.equal(helper.isBlockedMessage('普通系统消息'), false);
});

test('builds a safe classification prompt from the warning', () => {
  const prompt = helper.buildPrompt('⚠️ 自动提交未合并：主仓库（main）工作区有未提交改动：foo.txt');
  assert.match(prompt, /git status --short/);
  assert.match(prompt, /git diff/);
  assert.match(prompt, /\.gitignore/);
  assert.match(prompt, /提交/);
  assert.match(prompt, /移动到仓库约定的固定目录/);
  assert.match(prompt, /不要删除、覆盖/);
  assert.match(prompt, /foo\.txt/);
});

test('decorates a blocked warning with a review button and sends the prompt on click', () => {
  const doc = fakeDocument();
  const children = [];
  const element = {
    ownerDocument: doc,
    querySelector(selector) { return children.find(child => child.className === selector.slice(1)) || null; },
    appendChild(child) { children.push(child); },
  };
  let prompt = '';
  assert.equal(helper.decorate(element, '⚠️ 自动提交未合并：主仓库（main）工作区有未提交改动', value => { prompt = value; }), true);
  assert.equal(children.length, 1);
  children[0].click();
  assert.match(prompt, /请处理 MultiCC 自动提交被主仓库工作区阻塞/);
  assert.equal(helper.decorate(element, '⚠️ 自动提交未合并：主仓库（main）工作区有未提交改动', () => {}), true);
  assert.equal(children.length, 1);
});
