'use strict';
// 右下角那块提醒牌堆（public/air-notify-deck.js 画、air-task-notify.js 喂）的契约：
//   1. 服务端还挂着 attention 且用户尚未在本地消除的任务，刷新/新开标签页都要继续显示
//      （哪怕跨标签响铃水位 air:notify-heard 已经很高，也不能因为响过一次就吞掉卡片）；
//   2. 用户在任意一个标签页点了单卡 ✕ 或「全部消除」后，按每条任务的 attention.at 写入
//      localStorage（air:notify-dismissed），同源其他标签页经 storage 事件实时撤卡，
//      刷新也不再重复弹出已消除的旧消息；侧栏 .unseen 红点仍保留到真正打开任务；
//   3. 同一任务随后产生新消息（更高的 attention.at），突破本地水位后立刻重新弹出。
const test = require('node:test'), assert = require('node:assert/strict');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path');
const { withCdpHarness, findChromeBinary } = require('./helpers/cdp-harness');

// 2100 年：下面每条标记的 at 都小于它，等价于「都已经响过/见过」。
const SEEDED_HEARD = 4102444800000;

test('a still-pending mark keeps its card across a reload: the deck mirrors the row', async t => {
  if (!findChromeBinary()) return t.skip('Chrome required');
  const routes = {}, publicDir = path.resolve(__dirname, '../public');
  const json = body => ({ headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
  for (const file of fs.readdirSync(publicDir).filter(f => /\.(js|css|html)$/.test(f))) {
    const type = file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : 'text/html';
    routes['/' + file] = { body: fs.readFileSync(path.join(publicDir, file)), headers: { 'content-type': type } };
  }
  for (const file of fs.readdirSync(path.join(publicDir, 'shared')).filter(f => f.endsWith('.js'))) {
    routes['/shared/' + file] = { body: fs.readFileSync(path.join(publicDir, 'shared', file)), headers: { 'content-type': 'text/javascript' } };
  }
  routes['/air'] = routes['/air.html'];
  routes['/vendor/dompurify/purify.min.js'] = { body: fs.readFileSync(path.join(publicDir, 'vendor/dompurify/purify.min.js')), headers: { 'content-type': 'text/javascript' } };
  routes['/auth-client.js'] = { headers: { 'content-type': 'text/javascript' }, body: `window.multiccWsUrl=async url=>url` };

  const directories = [{ id: 'd1', name: 'Gapasea', path: '/projects/gapasea' }];
  // 三条待办标记：出错、等回答、完成 —— 优先级依次递减（牌堆折叠时最上面那张是最要紧的）。
  const marked = (id, title, runState, kind, at) => ({ id, dirId: 'd1', title, status: 'active', runState,
    updatedAt: 1000 + at, attention: { kind, at }, resource: { residency: 'planned', lease: 'idle' } });
  let tasks = [
    marked('tsk-err', '炸了的活', 'error', 'error', 9002),
    marked('tsk-wait', '等人回答的活', 'waiting', 'waiting', 9001),
    marked('tsk-ok', '跑完的活', 'succeeded', 'completed', 9000),
  ];
  routes['/api/air'] = () => json({ ok: true, directories, clis: ['codex'], migration: { errors: [] }, tasks, sessions: [] });
  routes['/api/cron'] = () => json([]);
  routes['/api/docs-registry'] = () => json([]);

  // 卡的种类写在 k-<kind> 上（air-notify-deck.js 的 render），不认文案 —— 与语言无关。
  const kinds = page => page.evaluate(`[...document.querySelectorAll('.task-notify-card:not(.is-leaving)')]
    .map(el => el.className.split(' ').find(cls => cls.startsWith('k-')).slice(2))`);
  const rows = page => page.evaluate(`[...document.querySelectorAll('#tasks button')]
    .filter(el => el.classList.contains('unseen')).map(el => el.dataset.task)`);

  await withCdpHarness({ routes, screenshotDir: path.join(os.tmpdir(), 'multicc-air-notify-deck-qa') }, async page => {
    await page.send('Emulation.setDeviceMetricsOverride', { width: 1200, height: 900, deviceScaleFactor: 1, mobile: false });
    await page.send('Page.addScriptToEvaluateOnNewDocument', { source:
      `try { localStorage.setItem('air:notify-heard', '${SEEDED_HEARD}'); } catch (_) {}` });
    await page.navigate('/air?dir=d1');
    await page.evaluate(String.raw`(() => {
      window.__errors = [];
      addEventListener('error', event => __errors.push(String(event.message)));
      addEventListener('unhandledrejection', event => __errors.push('unhandledrejection: ' + String(event.reason && event.reason.message)));
    })()`);

    // 前提先立住：页面读到的水位就是我们种下的那个高水位（否则下面证明不了什么）。
    assert.ok(await page.waitFor(`document.querySelectorAll('#tasks button.unseen').length === 3`,
      { timeoutMs: 15000, intervalMs: 200 }), 'the three marks show on the sidebar rows');
    assert.equal(await page.evaluate(`localStorage.getItem('air:notify-heard')`), String(SEEDED_HEARD),
      'the seeded watermark is what this page rang up to');
    assert.deepEqual((await rows(page)).sort(), ['tsk-err', 'tsk-ok', 'tsk-wait']);

    // 一进来就该有 —— 不是「等下一轮新标记」：标记早就挂在那里了。
    assert.ok(await page.waitFor(`document.querySelectorAll('.task-notify-card').length === 3`,
      { timeoutMs: 10000, intervalMs: 200 }), 'a pending mark has its card even though it was already rung');
    assert.deepEqual((await kinds(page)).sort(), ['completed', 'error', 'waiting']);
    assert.equal(await page.evaluate(`document.querySelector('.task-notify-card.is-top').className.split(' ')
      .find(cls => cls.startsWith('k-'))`), 'k-error', 'the most important card is on top');
    assert.equal(await page.evaluate(`document.querySelector('.task-notify-badge').textContent`), '3');

    // 未消除过时重载：标记还在且未被用户主动消除，右下角继续显示这 3 张卡。
    await page.navigate('/air?dir=d1');
    assert.ok(await page.waitFor(`document.querySelectorAll('.task-notify-card').length === 3`,
      { timeoutMs: 15000, intervalMs: 200 }), 'an undismissed pending mark survives a reload');

    // 开第二个同源浏览器标签页：同样能看到这 3 张未消除的卡。
    const tab2 = await page.openTab();
    await tab2.navigate('/air?dir=d1');
    assert.ok(await tab2.waitFor(`document.querySelectorAll('.task-notify-card:not(.is-leaving)').length === 3`,
      { timeoutMs: 15000, intervalMs: 200 }), 'second tab shows the same undismissed cards');

    // 点一下展开：三张卡沿弧线散开。
    await page.evaluate(`document.querySelector('.task-notify-card.is-top').click()`);
    assert.ok(await page.waitFor(`document.querySelector('.task-notify-deck').classList.contains('is-open')`,
      { timeoutMs: 5000, intervalMs: 100 }), 'clicking the folded deck fans it out');
    const spread = await page.evaluate(`[...document.querySelectorAll('.task-notify-card')]
      .map(el => { const r = el.getBoundingClientRect(); return [Math.round(r.x), Math.round(r.y)]; })`);
    assert.equal(new Set(spread.map(point => point.join(','))).size, 3, 'each card has its own place on the arc');
    await new Promise(resolve => setTimeout(resolve, 700));   // let the fan-out transition settle
    await page.screenshot('fanned-out.png');

    // 在 tab1 点掉最上面那张（k-error）：tab2 通过真实浏览器 storage 事件立刻同步去掉，只剩 2 张！
    await page.evaluate(`document.querySelector('.task-notify-card.k-error .task-complete-close').click()`);
    assert.ok(await tab2.waitFor(`document.querySelectorAll('.task-notify-card:not(.is-leaving)').length === 2`,
      { timeoutMs: 5000, intervalMs: 100 }), 'dismissing one card in tab1 removes it from tab2 immediately');
    assert.deepEqual((await kinds(tab2)).sort(), ['completed', 'waiting']);

    // 在 tab1 点「全部消除」：tab1 和 tab2 同时清空整摞牌堆。
    await page.evaluate(`document.querySelector('.task-notify-clear').click()`);
    assert.ok(await page.waitFor(`document.querySelector('.task-notify-deck').hidden === true`,
      { timeoutMs: 3000, intervalMs: 100 }), 'clear-all takes the whole deck off in one click');
    assert.ok(await tab2.waitFor(`document.querySelector('.task-notify-deck').hidden === true`,
      { timeoutMs: 5000, intervalMs: 100 }), 'clear-all syncs to tab2 immediately');

    // 重载：已消除过的这批旧标记不再重复弹出，但侧栏未读行仍保留（直到真正打开任务）。
    await page.navigate('/air?dir=d1');
    assert.ok(await page.waitFor(`document.querySelectorAll('#tasks button.unseen').length === 3`,
      { timeoutMs: 15000, intervalMs: 200 }), 'sidebar unseen marks stay until opened');
    assert.equal(await page.evaluate(`document.querySelectorAll('.task-notify-card:not(.is-leaving)').length`), 0,
      'locally dismissed alerts do not re-pop after reload');

    // 同一个任务 tsk-err 前后脚来了新消息（at: 9002 → 9900）：绝不被之前的消除吞掉，立刻重新弹出！
    tasks = [
      marked('tsk-err', '炸了的活', 'error', 'error', 9900),
      marked('tsk-wait', '等人回答的活', 'waiting', 'waiting', 9001),
      marked('tsk-ok', '跑完的活', 'succeeded', 'completed', 9000),
    ];
    await page.navigate('/air?dir=d1');
    assert.ok(await page.waitFor(`document.querySelectorAll('.task-notify-card:not(.is-leaving)').length === 1`,
      { timeoutMs: 15000, intervalMs: 200 }), 'follow-up alert on a previously dismissed task pops again');
    assert.deepEqual(await kinds(page), ['error']);
    await tab2.close();
    assert.equal(await page.evaluate(`(window.__errors || []).join(' | ')`), '', 'no page errors');
  });
});

test('succeeded sub-states render 达成目标 / 需要交互 / 执行成功 with matching tones in Air deck', async t => {
  if (!findChromeBinary()) return t.skip('Chrome required');
  const routes = {}, publicDir = path.resolve(__dirname, '../public');
  const json = body => ({ headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
  for (const file of fs.readdirSync(publicDir).filter(f => /\.(js|css|html)$/.test(f))) {
    const type = file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : 'text/html';
    routes['/' + file] = { body: fs.readFileSync(path.join(publicDir, file)), headers: { 'content-type': type } };
  }
  for (const file of fs.readdirSync(path.join(publicDir, 'shared')).filter(f => f.endsWith('.js'))) {
    routes['/shared/' + file] = { body: fs.readFileSync(path.join(publicDir, 'shared', file)), headers: { 'content-type': 'text/javascript' } };
  }
  routes['/air'] = routes['/air.html'];
  routes['/vendor/dompurify/purify.min.js'] = { body: fs.readFileSync(path.join(publicDir, 'vendor/dompurify/purify.min.js')), headers: { 'content-type': 'text/javascript' } };
  routes['/auth-client.js'] = { headers: { 'content-type': 'text/javascript' }, body: `window.multiccWsUrl=async url=>url` };

  const directories = [{ id: 'd1', name: 'Gapasea', path: '/projects/gapasea' }];
  const mk = (id, title, goalState, at) => ({
    id, dirId: 'd1', title, status: 'active', runState: 'succeeded', goalState,
    updatedAt: 1000 + at, attention: { kind: 'completed', at },
    resource: { residency: 'planned', lease: 'idle' },
  });
  const tasks = [
    mk('tsk-ach', '发小版本', 'achieved', 9001),
    mk('tsk-int', '确认方案', 'interact', 9000),
    mk('tsk-und', '刚跑完的活', null, 9002),
  ];
  routes['/api/air'] = () => json({ ok: true, directories, clis: ['codex'], migration: { errors: [] }, tasks, sessions: [] });
  routes['/api/cron'] = () => json([]);
  routes['/api/docs-registry'] = () => json([]);

  await withCdpHarness({ routes, screenshotDir: path.join(os.tmpdir(), 'multicc-air-notify-deck-substates') }, async page => {
    await page.send('Emulation.setDeviceMetricsOverride', { width: 1200, height: 900, deviceScaleFactor: 1, mobile: false });
    await page.send('Page.addScriptToEvaluateOnNewDocument', { source:
      `try { localStorage.setItem('multicc_lang', 'zh'); localStorage.setItem('air:notify-heard', '${SEEDED_HEARD}'); } catch (_) {}` });
    await page.navigate('/air?dir=d1');

    assert.ok(await page.waitFor(`document.querySelectorAll('.task-notify-card').length === 3`,
      { timeoutMs: 15000, intervalMs: 200 }), 'all three succeeded sub-state cards render');

    const cards = await page.evaluate(`[...document.querySelectorAll('.task-notify-card')].map(el => ({
      title: el.querySelector('.task-notify-title').textContent.trim(),
      body: el.querySelector('.task-notify-body').textContent.trim(),
      classes: el.className,
      titleColor: getComputedStyle(el.querySelector('.task-notify-title')).color,
      isTop: el.classList.contains('is-top'),
    }))`);

    const byBody = substr => cards.find(c => c.body.includes(substr));
    const interactCard = byBody('确认方案');
    const achievedCard = byBody('发小版本');
    const mutedCard = byBody('刚跑完的活');
    assert.ok(interactCard && achievedCard && mutedCard, 'each sub-state card is present');

    assert.equal(interactCard.title, '需要交互 ·');
    assert.equal(interactCard.body, '确认方案 需要交互');
    assert.equal(interactCard.isTop, true, 'interact ranks above achieved/muted in the deck');
    assert.match(interactCard.classes, /\bk-completed\b.*\bt-interact\b/);

    assert.equal(achievedCard.title, '达成目标 ·');
    assert.equal(achievedCard.body, '发小版本 已达成目标');
    assert.match(achievedCard.classes, /\bk-completed\b.*\bt-achieved\b/);

    assert.equal(mutedCard.title, '执行成功 ·');
    assert.equal(mutedCard.body, '刚跑完的活 执行成功');
    assert.match(mutedCard.classes, /\bk-completed\b.*\bt-muted\b/);

    // 三种子状态对应不同标题色（黄 / 绿 / 灰），和对话内状态栏保持同源区分。
    assert.equal(new Set([interactCard.titleColor, achievedCard.titleColor, mutedCard.titleColor]).size, 3,
      `three succeeded sub-states should have distinct colours: ${JSON.stringify([interactCard.titleColor, achievedCard.titleColor, mutedCard.titleColor])}`);
  });
});
