'use strict';
const test = require('node:test'), assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path');
const { withCdpHarness, findChromeBinary } = require('./helpers/cdp-harness');

test('chat width fills, limits, persists across frames/reload and fits narrow screens', async t => {
  if (!findChromeBinary()) return t.skip('Chrome required');
  const publicDir = path.resolve(__dirname, '../public'), routes = {};
  for (const file of ['chat-layout.js', 'chat-layout.css']) {
    routes['/' + file] = { body: fs.readFileSync(path.join(publicDir, file)), headers: {
      'content-type': file.endsWith('.js') ? 'text/javascript' : 'text/css',
    } };
  }
  const content = '<main><div id="history"><article>完整的聊天消息内容</article></div><form id="composer"><textarea>保留草稿</textarea></form></main>';
  routes['/frame'] = { body: '<!doctype html><meta charset="utf-8"><link rel="stylesheet" href="/chat-layout.css"><style>*{box-sizing:border-box}body{margin:0}main{width:100%}</style><body class="air">' + content + '<script src="/chat-layout.js"></script>' };
  routes['/'] = { body: '<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="/chat-layout.css"><style>body{margin:0}iframe{width:100%;height:600px;border:0}</style><button data-chat-layout>聊天宽度</button><iframe src="/frame"></iframe><script src="/chat-layout.js"></script>' };
  await withCdpHarness({ routes }, async page => {
    await page.send('Emulation.setDeviceMetricsOverride', { width: 1920, height: 1000, deviceScaleFactor: 1, mobile: false });
    await page.send('Page.addScriptToEvaluateOnNewDocument', { source: `addEventListener('error',e=>(window.__errors||=[]).push(e.message))` });
    await page.navigate('/');
    const frame = `document.querySelector('iframe').contentDocument`;
    assert.ok(await page.waitFor(`${frame}?.getElementById('composer')`));
    const width = () => page.evaluate(`${frame}.getElementById('composer').getBoundingClientRect().width`);
    assert.ok(await width() > 1800, 'default fills available width');
    await page.evaluate(`document.querySelector('[data-chat-layout]').click()`);
    assert.ok(await page.waitFor(`document.querySelector('dialog[open]')`));
    await page.evaluate(`document.querySelector('[name=limited]').click();const r=document.querySelector('[name=width]');r.value=1000;r.dispatchEvent(new Event('input'));document.querySelector('button[value=save]').click()`);
    assert.ok(await page.waitFor(`${frame}.getElementById('composer').getBoundingClientRect().width===1000`), JSON.stringify(await page.evaluate(`({errors:window.__errors,returnValue:document.querySelector('dialog')?.returnValue,storage:localStorage.getItem('multicc:chat-layout'),dialog:document.querySelector('dialog')?.outerHTML,frameStyle:${frame}.documentElement.style.cssText,width:${frame}.getElementById('composer').getBoundingClientRect().width,max:${frame}.defaultView.getComputedStyle(${frame}.getElementById('composer')).maxWidth})`)));
    assert.equal(await page.evaluate(`${frame}.querySelector('textarea').value`), '保留草稿');
    await page.navigate('/');
    assert.ok(await page.waitFor(`${frame}?.getElementById('composer')?.getBoundingClientRect().width===1000`));
    await page.evaluate(`document.querySelector('[data-chat-layout]').click();document.querySelector('[name=limited]').click();document.querySelector('button[value=cancel]').click()`);
    assert.equal(await width(), 1000, 'cancel keeps saved width');
    for (const viewport of [390, 320]) {
      await page.send('Emulation.setDeviceMetricsOverride', { width: viewport, height: 900, deviceScaleFactor: 1, mobile: true });
      assert.ok(await width() <= viewport);
      await page.evaluate(`document.querySelector('[data-chat-layout]').click()`);
      assert.ok(await page.evaluate(`document.querySelector('dialog').getBoundingClientRect().right<=innerWidth`));
      await page.evaluate(`document.querySelector('button[value=cancel]').click()`);
      assert.equal(await page.evaluate('document.documentElement.scrollWidth<=innerWidth'), true);
    }
    await page.send('Emulation.setDeviceMetricsOverride', { width: 1920, height: 1000, deviceScaleFactor: 1, mobile: false });
    await page.evaluate(`document.querySelector('[data-chat-layout]').click();document.querySelector('[name=reset]').click();document.querySelector('button[value=save]').click()`);
    assert.ok(await page.waitFor(`${frame}.getElementById('composer').getBoundingClientRect().width>1800`));
  });
});

test('session doctor keeps a readable log and its floating panel can be dragged or collapsed', async t => {
  if (!findChromeBinary()) return t.skip('Chrome required');
  const publicDir = path.resolve(__dirname, '../public');
  const routes = {};
  for (const file of ['chat-doctor.js', 'chat-doctor.css', 'chat-air.css']) {
    routes['/' + file] = { body: fs.readFileSync(path.join(publicDir, file)), headers: {
      'content-type': file.endsWith('.js') ? 'text/javascript' : 'text/css',
    } };
  }
  routes['/'] = { body: `<!doctype html><html lang="zh"><meta charset="utf-8">
    <meta name="viewport" content="width=device-width,initial-scale=1">
    <link rel="stylesheet" href="/chat-air.css"><link rel="stylesheet" href="/chat-doctor.css">
    <style>* { box-sizing: border-box; } body { font: 14px system-ui; }</style>
    <body class="air-chat"><button id="doctor-btn">诊断</button><div id="report"></div>
    <script src="/chat-doctor.js"></script><script>
    const events = [];
    let resume;
    let status = 'running';
    MultiCCChatDoctor.create({
      document, getSessionName: () => 'fixture', withToken: url => url,
      addSystemMsg: text => { document.getElementById('report').textContent = text; },
      translate: (key, params) => ({
        doctorPanelTitle: '🩺 会话医生', doctorPanelRunning: '诊断中…', doctorPanelDone: '已完成',
        doctorStarted: '会话医生已开始（只读）', airCollapse: '收起', airExpand: '展开',
        doctorReportDone: params?.summary,
      })[key] ?? key,
      sleep: () => new Promise(resolve => { resume = resolve; }),
      fetch: async (url, init) => ({ ok: true, json: async () => init?.method === 'POST'
        ? { runId: 'fixture' }
        : { run: { status, events, report: { summary: '诊断报告' } } } }),
    });
    window.stepDoctor = async (names, nextStatus = 'running') => {
      events.push(...names.map(name => ({ type: 'tool', name })));
      status = nextStatus;
      resume();
      await new Promise(requestAnimationFrame);
    };
    </script></body></html>` };

  await withCdpHarness({ routes }, async page => {
    const resize = (width, height, mobile = false) =>
      page.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    const panel = () => page.evaluate(`document.querySelector('.doctor-panel').getBoundingClientRect().toJSON()`);
    const log = `document.getElementById('doctor-process-log')`;
    const toggle = `document.querySelector('.doctor-panel-toggle')`;
    await resize(900, 680);
    await page.navigate('/');
    await page.evaluate(`document.getElementById('doctor-btn').click()`);
    assert.ok(await page.waitFor(log));
    await page.evaluate(`(async () => {
      for (let i = 0; i < 20; i++) await stepDoctor(['session_info', 'tail_log']);
      await stepDoctor(['inspect_' + 'long_tool_name_'.repeat(8)]);
    })()`);

    const rows = await page.evaluate(`(() => {
      const log = ${log};
      const heights = [...log.children].map(row => row.getBoundingClientRect().height);
      return { heights, verticalScroll: log.scrollHeight > log.clientHeight,
        horizontalScroll: log.scrollWidth > log.clientWidth,
        atEnd: log.scrollHeight - log.clientHeight - log.scrollTop <= 1 };
    })()`);
    assert.equal(rows.heights.length, 22);
    assert.ok(rows.heights.every(height => height >= 24), 'log rows keep their line height');
    assert.ok(rows.heights.at(-1) > rows.heights[1], 'long tool names wrap');
    assert.deepEqual([rows.verticalScroll, rows.horizontalScroll, rows.atEnd], [true, false, true]);
    await page.evaluate(`${log}.scrollTop = 0; stepDoctor(['chat_tail'])`);
    assert.equal(await page.evaluate(`${log}.scrollTop`), 0, 'reading earlier lines is not interrupted');

    const initial = await panel();
    const from = { x: initial.left + 24, y: initial.top + 22 };
    const to = { x: 84, y: 72 };
    await page.send('Input.dispatchMouseEvent', { type: 'mousePressed', ...from, button: 'left', buttons: 1, clickCount: 1 });
    await page.send('Input.dispatchMouseEvent', { type: 'mouseMoved', ...to, button: 'left', buttons: 1 });
    await page.send('Input.dispatchMouseEvent', { type: 'mouseReleased', ...to, button: 'left', clickCount: 1 });
    const moved = await panel();
    assert.deepEqual([moved.left, moved.top], [60, 50], 'the title bar moves the panel with the mouse');

    await page.evaluate(`${toggle}.click()`);
    assert.equal(await page.evaluate(`${toggle}.getAttribute('aria-expanded')`), 'false');
    assert.equal(await page.evaluate(`getComputedStyle(${log}).display`), 'none');
    assert.ok((await panel()).width < moved.width, 'collapsed panel takes less space');
    await page.evaluate(`stepDoctor(['worktree_status'])`);
    await page.evaluate(`${toggle}.click()`);
    assert.equal(await page.evaluate(`${toggle}.getAttribute('aria-expanded')`), 'true');
    assert.match(await page.evaluate(`${log}.lastChild.textContent`), /worktree_status/);

    await resize(320, 520, true);
    await page.send('Emulation.setTouchEmulationEnabled', { enabled: true });
    assert.ok(await page.waitFor(`document.querySelector('.doctor-panel').getBoundingClientRect().right <= 308`));
    const narrow = await panel();
    await page.send('Input.dispatchTouchEvent', {
      type: 'touchStart', touchPoints: [{ x: narrow.left + 24, y: narrow.top + 22 }],
    });
    await page.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: 38, y: 18 }] });
    await page.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    assert.ok(await page.waitFor(`document.querySelector('.doctor-panel').getBoundingClientRect().top === 12`));
    assert.equal(await page.evaluate(`${toggle}.getAttribute('aria-expanded')`), 'true');
    assert.equal(await page.evaluate(`document.getElementById('report').textContent`), '');
    await page.evaluate(`stepDoctor([], 'done')`);
    assert.equal(await page.evaluate(`document.querySelector('.doctor-panel-status').textContent`), '已完成');
    assert.match(await page.evaluate(`document.getElementById('report').textContent`), /诊断报告/);
  });
});
