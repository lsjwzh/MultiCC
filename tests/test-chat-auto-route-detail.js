'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const detailApi = require('../public/chat-auto-route-detail');

function createFakeDom() {
  const listeners = new Map();
  class FakeEl {
    constructor(tag) {
      this.nodeType = 1;
      this.tagName = String(tag).toUpperCase();
      this.className = '';
      this.id = '';
      this.hidden = false;
      this.title = '';
      this.type = '';
      this.dataset = {};
      this.attributes = {};
      this.style = {};
      this.children = [];
      this.parentNode = null;
      this.ownerDocument = doc;
      this._listeners = new Map();
      this._text = '';
      this.classList = {
        add: (...names) => {
          const set = new Set(this.className.split(/\s+/).filter(Boolean));
          for (const n of names) if (n) set.add(n);
          this.className = [...set].join(' ');
        },
        remove: (...names) => {
          const set = new Set(this.className.split(/\s+/).filter(Boolean));
          for (const n of names) set.delete(n);
          this.className = [...set].join(' ');
        },
        toggle: (name, force) => {
          const has = this.classList.contains(name);
          const next = force === undefined ? !has : Boolean(force);
          if (next) this.classList.add(name);
          else this.classList.remove(name);
          return next;
        },
        contains: (name) => this.className.split(/\s+/).includes(name),
      };
    }
    get textContent() {
      if (this.children.length === 0) return this._text;
      return this.children.map(c => c.textContent).join('');
    }
    set textContent(v) {
      this.children = [];
      this._text = String(v ?? '');
    }
    appendChild(child) {
      child.parentNode = this;
      this.children.push(child);
      return child;
    }
    remove() {
      if (!this.parentNode) return;
      const idx = this.parentNode.children.indexOf(this);
      if (idx >= 0) this.parentNode.children.splice(idx, 1);
      this.parentNode = null;
    }
    setAttribute(k, v) {
      this.attributes[k] = String(v);
    }
    getAttribute(k) {
      return this.attributes[k];
    }
    addEventListener(type, fn) {
      if (!this._listeners.has(type)) this._listeners.set(type, []);
      this._listeners.get(type).push(fn);
    }
    click() {
      const fns = this._listeners.get('click') || [];
      for (const fn of fns) fn({ target: this, stopPropagation() {} });
    }
    querySelectorAll(sel) {
      const out = [];
      const match = (el) => {
        if (sel.startsWith('.')) return el.classList.contains(sel.slice(1));
        if (sel.startsWith('#')) return el.id === sel.slice(1);
        if (sel.startsWith('[data-tab="')) {
          const val = sel.slice('[data-tab="'.length, -2);
          return el.dataset.tab === val;
        }
        if (sel.startsWith('[data-panel="')) {
          const val = sel.slice('[data-panel="'.length, -2);
          return el.dataset.panel === val;
        }
        return el.tagName === sel.toUpperCase();
      };
      const walk = (el) => {
        for (const c of el.children) {
          if (match(c)) out.push(c);
          walk(c);
        }
      };
      walk(this);
      return out;
    }
    querySelector(sel) {
      return this.querySelectorAll(sel)[0] || null;
    }
  }

  const doc = {
    body: null,
    createElement(tag) {
      return new FakeEl(tag);
    },
    getElementById(id) {
      return doc.body.querySelector(`#${id}`);
    },
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type).add(fn);
    },
    removeEventListener(type, fn) {
      listeners.get(type)?.delete(fn);
    },
    dispatchKey(key) {
      for (const fn of [...(listeners.get('keydown') || [])]) fn({ key });
    },
  };
  doc.body = new FakeEl('body');
  return doc;
}

test('decorateNote appends a detail button once and opens the full trace modal with request/response tabs', () => {
  const doc = createFakeDom();
  const note = doc.createElement('div');
  note.className = 'msg system-msg';
  note.textContent = '🧭 智能判定：复杂任务（涉及判定与界面改动）· 判定模型 deepseek-v4-flash → DeepSeek Flash（deepseek-flash）';
  doc.body.appendChild(note);

  const payload = {
    version: 1,
    mode: 'auto',
    routePhase: 'selected',
    providerId: 'p-ds',
    providerName: 'DeepSeek Flash',
    model: 'deepseek-flash',
    effort: 'high',
    tier: 'complex',
    routing: {
      source: 'smart',
      evaluatorSource: 'aux',
      evaluatorModel: 'deepseek-v4-flash',
      tier: 'complex',
      tierLabel: '复杂',
      evalReason: '涉及判定与界面改动',
      latencyMs: 2264,
      reasonSummary: 'AI 直选 · 复杂任务 → DeepSeek Flash',
      trace: {
        version: 1,
        request: {
          homeCli: 'claude',
          preference: 'quality',
          preferenceLabel: '质量优先',
          allowAutoEffort: true,
          preferMaxQuota: true,
          sticky: true,
          allowCrossTrust: true,
          allowCrossCli: false,
          customRules: '优先使用官方线路',
          promptText: '给智能胶囊增加升降档按钮',
          candidateCount: 2,
          candidates: [
            { index: 0, cli: 'claude', providerId: 'p-ds', providerName: 'DeepSeek Flash', modelOptions: ['deepseek-flash'], remainingPercent: 95, healthState: 'healthy' },
            { index: 1, cli: 'claude', providerId: 'p-bad', providerName: 'Claude', modelOptions: ['claude-opus-5'], remainingPercent: 0, healthState: 'cooling_down', guardBlockedReason: 'auth_error' },
          ],
        },
        evaluator: {
          ok: true,
          evaluator: 'aux',
          model: 'deepseek-v4-flash',
          latencyMs: 2264,
          cacheHit: false,
          timeoutMs: 2500,
          maxTokens: 2048,
          systemPrompt: '你是 MultiCC 的智能切换路由决策器',
          userPrompt: '可用线路与模型/强度表：\n[#0] DeepSeek Flash',
          rawResponse: '{"tier":"complex","selectedProviderId":"p-ds"}',
          parsedVerdict: { tier: 'complex', selectedProviderId: 'p-ds', selectedModel: 'deepseek-flash' },
        },
        response: {
          decisionMode: 'ai_direct',
          aiDirectPicked: true,
          demand: { tier: 'complex', tierLabel: '复杂', domain: 'coding', complexity: 78, requiredScore: 76, confidence: 0.92, source: 'aux', reason: '涉及判定与界面改动' },
          chosen: { candidateIndex: 0, providerId: 'p-ds', providerName: 'DeepSeek Flash', model: 'deepseek-flash', effort: 'high', totalScore: 91.5, effectiveIntelligence: 94, remainingPercent: 95, reason: 'AI 直选' },
          alternatives: [],
          skipped: [{ candidateIndex: 1, cli: 'claude', providerId: 'p-bad', providerName: 'Claude', reason: 'route_health:auth_error' }],
          healthNotes: ['Claude 凭据异常'],
          reasonSummary: 'AI 直选 · 复杂任务 → DeepSeek Flash',
        },
      },
    },
  };

  detailApi.decorateNote(note, payload);
  // Idempotent on second call (e.g., replay adoption)
  detailApi.decorateNote(note, payload);
  assert.equal(note.querySelectorAll('.auto-route-detail-btn').length, 1);
  assert.ok(note.classList.contains('auto-route-msg'));

  const btn = note.querySelector('.auto-route-detail-btn');
  assert.equal(btn.textContent, '详细');
  btn.click();

  const backdrop = doc.getElementById('auto-route-detail-backdrop');
  assert.ok(backdrop, 'modal backdrop should be mounted');
  assert.ok(backdrop.textContent.includes('AI 直选'));
  assert.ok(backdrop.textContent.includes('DeepSeek Flash'));
  assert.ok(backdrop.textContent.includes('route_health:auth_error'));

  // Switch to Request tab
  const reqTab = backdrop.querySelector('[data-tab="request"]');
  const reqPanel = backdrop.querySelector('[data-panel="request"]');
  const overviewPanel = backdrop.querySelector('[data-panel="overview"]');
  reqTab.click();
  assert.equal(reqPanel.hidden, false);
  assert.equal(overviewPanel.hidden, true);
  assert.ok(reqPanel.textContent.includes('优先使用官方线路'));
  assert.ok(reqPanel.textContent.includes('你是 MultiCC 的智能切换路由决策器'));

  // Switch to Response tab
  const respTab = backdrop.querySelector('[data-tab="response"]');
  const respPanel = backdrop.querySelector('[data-panel="response"]');
  respTab.click();
  assert.equal(respPanel.hidden, false);
  assert.ok(respPanel.textContent.includes('{"tier":"complex","selectedProviderId":"p-ds"}'));

  // Escape closes modal
  doc.dispatchKey('Escape');
  assert.equal(doc.getElementById('auto-route-detail-backdrop'), null);
});

test('legacy autoRoute record without trace opens modal cleanly with summary fallback notice', () => {
  const doc = createFakeDom();
  const legacyPayload = {
    version: 1,
    mode: 'auto',
    routePhase: 'selected',
    providerId: 'd7a3b5ec-8dc4-4585-85c0-040affceb538',
    providerName: 'DeepSeek Flash',
    model: 'deepseek-flash',
    effort: 'high',
    tier: 'complex',
    routing: {
      source: 'smart',
      evaluatorSource: 'aux',
      evaluatorModel: 'deepseek-v4-flash',
      tier: 'complex',
      tierLabel: '复杂',
      evalReason: '路由UI新增升降档按钮，涉及判定与界面改动',
      latencyMs: 2264.07,
      reasonSummary: 'AI 直选 · 复杂任务',
    },
  };

  const backdrop = detailApi.openModal(legacyPayload, { document: doc });
  assert.ok(backdrop);
  assert.ok(backdrop.textContent.includes('路由详细追踪上线之前'));
  assert.ok(backdrop.textContent.includes('路由UI新增升降档按钮，涉及判定与界面改动'));
  assert.ok(backdrop.textContent.includes('2.26 s'));

  // Backdrop click closes modal
  backdrop.click();
  assert.equal(doc.getElementById('auto-route-detail-backdrop'), null);
});
