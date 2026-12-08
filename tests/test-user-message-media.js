'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

const ROOT = path.join(__dirname, '..');
const media = require('../public/shared/user-message-media');
const { createHistoryView } = require('../public/chat-history-view');
const chatQuote = require('../public/chat-quote');

test('parseUserMessageMedia extracts bare image path from user message screenshot pattern', () => {
  const raw = 'Goldendoodle 的真实形象如图。感觉没有那么有辨识度或者真实。。你能调整几个样本再来看看吗\n/var/folders/qw/r722lph51psgw7_0nstf85rm0000gp/T/multicc_1796719880765_9f8aad64.png';
  const parsed = media.parseUserMessageMedia(raw);
  assert.equal(parsed.displayText, 'Goldendoodle 的真实形象如图。感觉没有那么有辨识度或者真实。。你能调整几个样本再来看看吗');
  assert.equal(parsed.media.length, 1);
  assert.deepEqual(parsed.media[0], {
    kind: 'image',
    path: '/var/folders/qw/r722lph51psgw7_0nstf85rm0000gp/T/multicc_1796719880765_9f8aad64.png',
    displayName: 'multicc_1796719880765_9f8aad64.png',
    remoteUrl: null,
  });
});

test('parseUserMessageMedia cleans Air attachment prefix lines for zh and en', () => {
  const zh = '帮我看看这个需求\n\n附件：/var/folders/qw/T/multicc_1796719957649_826016bd.png /tmp/spec.pdf';
  const parsedZh = media.parseUserMessageMedia(zh);
  assert.equal(parsedZh.displayText, '帮我看看这个需求');
  assert.equal(parsedZh.media.length, 2);
  assert.equal(parsedZh.media[0].kind, 'image');
  assert.equal(parsedZh.media[1].kind, 'file');
  assert.equal(parsedZh.media[1].displayName, 'spec.pdf');

  const en = 'Review these files\n\nAttachments:\n/tmp/a.jpg /tmp/b.csv';
  const parsedEn = media.parseUserMessageMedia(en);
  assert.equal(parsedEn.displayText, 'Review these files');
  assert.equal(parsedEn.media.length, 2);
  assert.equal(parsedEn.media[0].kind, 'image');
  assert.equal(parsedEn.media[1].kind, 'file');
});

test('parseUserMessageMedia keeps plain code/doc paths untouched while extracting uploaded temp files', () => {
  const prose = '请修改 /Users/me/project/server.js 和 /tmp/notes.txt 的逻辑';
  const parsedProse = media.parseUserMessageMedia(prose);
  assert.equal(parsedProse.displayText, prose);
  assert.equal(parsedProse.media.length, 0);

  const uploaded = '帮我总结 /var/folders/qw/T/multicc_1796719957649_826016bd.pdf 的要点';
  const parsedUploaded = media.parseUserMessageMedia(uploaded);
  assert.equal(parsedUploaded.displayText, '帮我总结 的要点');
  assert.equal(parsedUploaded.media.length, 1);
  assert.equal(parsedUploaded.media[0].kind, 'file');
  assert.equal(parsedUploaded.media[0].displayName, 'multicc_1796719957649_826016bd.pdf');
});

test('parseUserMessageMedia protects [annotation] blocks and supports markdown, download URLs, file:// and Windows paths', () => {
  const raw = [
    '[annotation]source=/tmp/ignored.png[/annotation]',
    '看这两张 ![图1](/tmp/one.webp) 和 `http://127.0.0.1:3000/api/download?path=%2Ftmp%2Ftwo.png&inline=1`。',
    '还有 file:///Users/a/pic%203.jpg 和 C:\\Users\\dev\\shot.png',
  ].join('\n');
  const parsed = media.parseUserMessageMedia(raw);
  assert.ok(parsed.displayText.includes('[annotation]source=/tmp/ignored.png[/annotation]'));
  assert.deepEqual(parsed.media.map(m => m.path), [
    '/tmp/one.webp',
    '/tmp/two.png',
    '/Users/a/pic 3.jpg',
    'C:\\Users\\dev\\shot.png',
  ]);
  assert.equal(parsed.media[1].remoteUrl, 'http://127.0.0.1:3000/api/download?path=%2Ftmp%2Ftwo.png&inline=1');
});

test('parseUserMessageMedia rejects embedded substrings and deduplicates repeated paths', () => {
  const raw = 'ignore ./tmp/a.png and https://example.com/data/b.png but show /tmp/c.png and /tmp/c.png';
  const parsed = media.parseUserMessageMedia(raw);
  assert.equal(parsed.media.length, 1);
  assert.equal(parsed.media[0].path, '/tmp/c.png');
  assert.ok(parsed.displayText.includes('./tmp/a.png'));
  assert.ok(parsed.displayText.includes('https://example.com/data/b.png'));
});

test('classifyAttachmentKind and buildDownloadUrl handle tokens and machine scope', () => {
  assert.equal(media.isImageAttachmentPath('photo.PNG', ''), true);
  assert.equal(media.classifyAttachmentKind('clip.mp4', ''), 'video');
  assert.equal(media.classifyAttachmentKind('voice.m4a', ''), 'audio');
  assert.equal(media.classifyAttachmentKind('doc.pdf', ''), 'pdf');
  assert.equal(media.classifyAttachmentKind('README.md', ''), 'text');
  assert.equal(media.classifyAttachmentKind('archive.zip', ''), 'file');

  const url = media.buildDownloadUrl('/tmp/a b.png', {
    inline: true,
    withToken: u => `${u}&token=abc`,
    machineScope: { http: u => `/api/machines/m1/proxy${u}` },
  });
  assert.equal(url, '/api/machines/m1/proxy/api/download?path=%2Ftmp%2Fa%20b.png&inline=1&token=abc');
});

function createMiniDom() {
  class MiniClassList {
    constructor() { this.set = new Set(); }
    add(...names) { names.forEach(n => this.set.add(n)); }
    remove(...names) { names.forEach(n => this.set.delete(n)); }
    contains(n) { return this.set.has(n); }
    toggle(n, force) {
      if (force === true) this.set.add(n);
      else if (force === false) this.set.delete(n);
      else if (this.set.has(n)) this.set.delete(n);
      else this.set.add(n);
    }
    toString() { return [...this.set].join(' '); }
  }
  class MiniEl {
    constructor(tag) {
      this.tagName = String(tag).toUpperCase();
      this.nodeType = 1;
      this.children = [];
      this.parentNode = null;
      this.dataset = {};
      this.style = {};
      this.attrs = {};
      this.listeners = new Map();
      this.classList = new MiniClassList();
      this._textContent = '';
      this.open = false;
      this.isConnected = true;
    }
    set className(v) {
      this.classList.set = new Set(String(v || '').split(/\s+/).filter(Boolean));
    }
    get className() { return this.classList.toString(); }
    set textContent(v) { this._textContent = String(v == null ? '' : v); this.children = []; }
    get textContent() { return this.children.length ? this.children.map(c => c.textContent).join('') : this._textContent; }
    setAttribute(k, v) { this.attrs[k] = String(v); }
    getAttribute(k) { return this.attrs[k] ?? null; }
    appendChild(child) {
      if (child.parentNode) child.remove();
      child.parentNode = this;
      this.children.push(child);
      return child;
    }
    append(...nodes) { nodes.forEach(n => this.appendChild(n)); }
    replaceChildren(...nodes) {
      this.children.forEach(c => { c.parentNode = null; });
      this.children = [];
      nodes.forEach(n => this.appendChild(n));
    }
    remove() {
      if (!this.parentNode) return;
      const i = this.parentNode.children.indexOf(this);
      if (i >= 0) this.parentNode.children.splice(i, 1);
      this.parentNode = null;
    }
    addEventListener(type, fn) {
      if (!this.listeners.has(type)) this.listeners.set(type, []);
      this.listeners.get(type).push(fn);
    }
    emit(type, ev = {}) {
      for (const fn of this.listeners.get(type) || []) fn(ev);
    }
    showModal() { this.open = true; }
    close() { this.open = false; this.emit('close', {}); }
    querySelectorAll(sel) {
      const out = [];
      const visit = node => {
        for (const c of node.children || []) {
          if (matches(c, sel)) out.push(c);
          visit(c);
        }
      };
      visit(this);
      return out;
    }
    querySelector(sel) { return this.querySelectorAll(sel)[0] || null; }
    cloneNode() { return this; }
  }
  function matches(el, sel) {
    if (sel === '[data-preview-url]') return !!el.dataset.previewUrl;
    if (sel === '.attach-chip[data-path]') return el.classList.contains('attach-chip') && !!el.dataset.path;
    if (sel === '.chip-thumb') return el.classList.contains('chip-thumb');
    if (sel === '.lb-close') return el.classList.contains('lb-close');
    if (sel === '.lb-name') return el.classList.contains('lb-name');
    if (sel === 'img') return el.tagName === 'IMG';
    if (sel.startsWith('.')) return sel.slice(1).split('.').every(c => el.classList.contains(c));
    return el.tagName === sel.toUpperCase();
  }
  const body = new MiniEl('body');
  const docListeners = new Map();
  const document = {
    body,
    createElement: tag => new MiniEl(tag),
    getElementById: () => null,
    addEventListener(type, fn) {
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    },
    emit(type, ev = {}) {
      for (const fn of docListeners.get(type) || []) fn(ev);
    },
  };
  return { document, body, MiniEl };
}

test('chat-history-view renders inline user image thumbnails and preserves rawText for quote', () => {
  const { document } = createMiniDom();
  const messagesEl = document.createElement('div');
  const lightboxCalls = [];
  const previewCalls = [];
  const view = createHistoryView({
    document,
    messagesEl,
    withToken: u => `${u}&tok=1`,
    openLightbox: (src, name) => lightboxCalls.push({ src, name }),
    openAttachmentPreview: item => previewCalls.push(item),
  });

  const raw = '看下这张图\n附件：/var/folders/qw/T/multicc_1796719880765_9f8aad64.png /tmp/doc.pdf';
  const node = view.createUserNode(raw, 'c1');
  assert.equal(node.classList.contains('has-media'), true);
  assert.equal(node.dataset.rawText, raw);
  assert.equal(chatQuote.textOf(node), raw);

  const textEl = node.querySelector('.user-msg-text');
  assert.equal(textEl.textContent, '看下这张图');

  const imgBtn = node.querySelector('.user-msg-image-btn');
  assert.ok(imgBtn);
  const img = imgBtn.querySelector('img');
  assert.equal(img.src, '/api/download?path=%2Fvar%2Ffolders%2Fqw%2FT%2Fmulticc_1796719880765_9f8aad64.png&inline=1&tok=1');
  imgBtn.onclick({ stopPropagation() {} });
  assert.equal(lightboxCalls.length, 1);
  assert.equal(lightboxCalls[0].name, 'multicc_1796719880765_9f8aad64.png');

  const fileChip = node.querySelector('.user-msg-file-chip');
  assert.ok(fileChip);
  fileChip.onclick({ stopPropagation() {} });
  assert.equal(previewCalls.length, 1);
  assert.equal(previewCalls[0].path, '/tmp/doc.pdf');

  // Plain text user message keeps simple DOM with no media wrapper
  const plain = view.createUserNode('hello world', 'c2');
  assert.equal(plain.classList.contains('has-media'), false);
  assert.equal(plain.textContent, 'hello world');
});

test('attachment-preview renders Air quick-task chips with thumbnails, click-to-preview dialog, and remove', async () => {
  const { document, body } = createMiniDom();
  const revoked = [];
  const fakeWindow = {
    document,
    MultiCCUserMessageMedia: media,
    URL: {
      createObjectURL: file => `blob:test/${file.name}`,
      revokeObjectURL: url => revoked.push(url),
    },
    FormData: class {
      constructor() { this.entries = []; }
      append(k, v, n) { this.entries.push([k, v, n]); }
    },
    t: (key, params) => (key === 'airQuickUploading' ? `上传中 · ${params.name}` : key),
  };
  const ctx = vm.createContext({ window: fakeWindow, console, URL: fakeWindow.URL, FormData: fakeWindow.FormData });
  vm.runInContext(fs.readFileSync(path.join(ROOT, 'public/shared/attachment-preview.js'), 'utf8'), ctx);
  const preview = fakeWindow.MultiCCAttachmentPreview;

  const container = document.createElement('div');
  const attachButton = document.createElement('button');
  const fileInput = { value: 'dirty' };

  const pngFile = { name: 'hero.png', type: '', size: 2048 };
  const mdFile = {
    name: 'brief.md',
    type: 'text/markdown',
    size: 12,
    async text() { return '# hello md'; },
    slice() { return { async text() { return '# hello md'; } }; },
  };
  const fetchFn = async (_url, _opts) => ({
    ok: true,
    status: 200,
    async json() { return { path: '/tmp/multicc_1_aaaa.bin' }; },
  });

  await preview.uploadQuickTaskFiles([pngFile, mdFile], {
    document,
    container,
    attachButton,
    fileInput,
    fetch: fetchFn,
    isAttachEnabled: () => true,
  });

  assert.equal(fileInput.value, '');
  assert.equal(attachButton.disabled, false);
  assert.equal(container.children.length, 2);

  // Image chip (even with empty MIME) gets thumbnail & click-to-preview
  const imgChip = container.children[0];
  assert.equal(imgChip.classList.contains('quick-task-file'), true);
  assert.equal(imgChip.classList.contains('is-image'), true);
  assert.equal(imgChip.dataset.path, '/tmp/multicc_1_aaaa.bin');
  assert.equal(imgChip.querySelector('.quick-task-file-thumb').src, 'blob:test/hero.png');

  imgChip.onclick({ target: imgChip });
  const imgDialog = body.querySelector('.mc-attach-preview-dialog');
  assert.ok(imgDialog);
  assert.equal(imgDialog.open, true);
  assert.equal(imgDialog.querySelector('.mc-ap-img').src, 'blob:test/hero.png');

  // Remove button inside preview removes chip & revokes object URL
  const removeBtn = imgDialog.querySelector('.mc-ap-btn.is-danger');
  assert.ok(removeBtn);
  removeBtn.onclick();
  assert.equal(container.children.length, 1);
  assert.deepEqual(revoked, ['blob:test/hero.png']);

  // Non-image text chip opens text preview in dialog
  const mdChip = container.children[0];
  mdChip.onclick({ target: mdChip });
  await new Promise(r => setTimeout(r, 0));
  const mdDialog = body.querySelector('.mc-attach-preview-dialog');
  assert.ok(mdDialog);
  assert.equal(mdDialog.querySelector('.mc-ap-text').textContent, '# hello md');
  preview.close();
});

test('chat-composer previews both empty-MIME images and non-image materials, revoking blob URLs on send', async () => {
  const { document } = createMiniDom();
  const revoked = [];
  const previewCalls = [];
  const lightbox = document.createElement('div');
  const lbImg = document.createElement('img');
  const lbName = document.createElement('span');
  lbName.className = 'lb-name';
  const lbClose = document.createElement('span');
  lbClose.className = 'lb-close';
  lightbox.append(lbClose, lbImg, lbName);

  document.getElementById = id => (id === 'img-lightbox' ? lightbox : null);
  const attachArea = document.createElement('div');
  const input = { value: 'hello', style: {}, scrollHeight: 32, addEventListener() {} };

  const fakeWindow = {
    document,
    navigator: { userAgent: 'Desktop' },
    location: { protocol: 'http:', host: '127.0.0.1:3000' },
    MultiCCUserMessageMedia: media,
    MultiCCAttachmentPreview: { open: (item, opts) => previewCalls.push({ item, opts }) },
    URL: {
      createObjectURL: file => `blob:chat/${file.name}`,
      revokeObjectURL: url => revoked.push(url),
    },
    FormData: class { append() {} },
    setTimeout,
    clearTimeout,
  };
  const ctx = vm.createContext({ window: fakeWindow, console, setTimeout, clearTimeout });
  vm.runInContext(fs.readFileSync(path.join(ROOT, 'public/voice-composer.js'), 'utf8'), ctx);
  vm.runInContext(fs.readFileSync(path.join(ROOT, 'public/chat-composer.js'), 'utf8'), ctx);

  const sent = [];
  const composer = fakeWindow.MultiCCChatComposer.createComposer({
    window: fakeWindow,
    document,
    elements: { input, attachArea },
    fetch: async () => ({ ok: true, async json() { return { path: '/tmp/multicc_9_abcd.png' }; } }),
    isSocketOpen: () => true,
    transportSend: payload => { sent.push(payload); return true; },
  });

  await composer.uploadFile({ name: 'shot.png', type: '', size: 100 });
  await composer.uploadFile({ name: 'spec.pdf', type: 'application/pdf', size: 500 });

  assert.equal(attachArea.children.length, 2);
  // Click image chip → opens lightbox, Escape closes it
  attachArea.children[0].onclick({ target: attachArea.children[0] });
  assert.equal(lightbox.classList.contains('show'), true);
  assert.equal(lbImg.src, 'blob:chat/shot.png');
  document.emit('keydown', { key: 'Escape' });
  assert.equal(lightbox.classList.contains('show'), false);

  // Click non-image chip → opens MultiCCAttachmentPreview with onRemove
  attachArea.children[1].onclick({ target: attachArea.children[1] });
  assert.equal(previewCalls.length, 1);
  assert.equal(previewCalls[0].item.name, 'spec.pdf');
  assert.equal(typeof previewCalls[0].item.onRemove, 'function');

  // Sending message clears chips and revokes preview blob URL
  assert.equal(composer.send(), true);
  assert.equal(sent.length, 1);
  assert.deepEqual(revoked, ['blob:chat/shot.png']);
});

test('chat.html, air.html, and index.html wire shared media parser and attachment preview assets', () => {
  for (const file of ['public/chat.html', 'public/air.html', 'public/index.html']) {
    const html = fs.readFileSync(path.join(ROOT, file), 'utf8');
    assert.match(html, /shared\/attachment-preview\.css/, `${file} should load attachment-preview.css`);
    assert.match(html, /shared\/user-message-media\.js/, `${file} should load user-message-media.js`);
    assert.match(html, /shared\/attachment-preview\.js/, `${file} should load attachment-preview.js`);
  }
});
