'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const { withCdpHarness, findChromeBinary } = require('./helpers/cdp-harness');
const json = value => ({ headers: { 'content-type': 'application/json; charset=utf-8' }, body: JSON.stringify(value) });

function assets() {
  const routes = {};
  const root = path.resolve(__dirname, '../public');
  for (const name of fs.readdirSync(root).filter(n => /\.(html|css|js|svg)$/.test(n))) {
    const ext = path.extname(name);
    const type = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.svg': 'image/svg+xml' }[ext];
    routes[`/${name}`] = { headers: { 'content-type': `${type}; charset=utf-8` }, body: fs.readFileSync(path.join(root, name)) };
  }
  for (const name of fs.readdirSync(path.join(root, 'shared')).filter(n => n.endsWith('.js'))) {
    routes[`/shared/${name}`] = {
      headers: { 'content-type': 'text/javascript' },
      body: fs.readFileSync(path.join(root, 'shared', name)),
    };
  }
  routes['/air'] = routes['/air.html'];
  return routes;
}

test('computer rail switches full Air shell between entry and remote computers with strict scope isolation', { timeout: 60000 }, async t => {
  if (!findChromeBinary()) return t.skip('Chrome required');
  const routes = assets();
  const snapshot = (name, tasks = []) => ({
    ok: true,
    cursor: 'g1:1',
    directories: [{ id: 'same-dir', name, path: `/projects/${name}` }],
    tasks,
    attentionTasks: [],
    sessions: [],
    clis: ['codex'],
    migration: { errors: [] },
  });
  let remoteMachines = [{ id: 'machine_remote', name: '工作电脑', local: false, origin: 'https://remote.example' }];
  const entrySnap = () => json(snapshot('入口目录'));
  const remoteSnap = () => json(snapshot('远程目录', [
    { id: 'rt1', dirId: 'same-dir', title: '远程构建', status: 'active', runState: 'running', updatedAt: Date.now() },
  ]));
  routes['/api/air'] = entrySnap;
  routes['/api/air/sync'] = entrySnap;
  routes['/api/cron'] = json([]);
  routes['/api/ui-layout'] = json({});
  routes['/api/docs-registry'] = json([]);
  routes['/api/external-fleets'] = json({ fleets: [] });
  routes['/api/settings/power'] = json({ available: false });
  routes['/api/aux/config'] = json({ providerId: 'configured' });
  routes['/api/machines'] = () => json({
    self: { id: 'machine_entry', name: '入口电脑', local: true },
    machines: remoteMachines,
  });
  routes['/api/machines/grants'] = json({ grants: [{ id: 'grant_1', name: '办公室电脑' }] });
  routes['/api/machines/self'] = json({ id: 'machine_entry', name: '入口电脑', local: true });
  routes['/api/machines/machine_remote/proxy/api/machines/self'] = json({ id: 'machine_remote', name: '工作电脑', local: true });
  routes['/api/machines/machine_remote/proxy/api/air'] = remoteSnap;
  routes['/api/machines/machine_remote/proxy/api/air/sync'] = remoteSnap;
  routes['/api/machines/machine_remote/proxy/api/cron'] = json([]);
  routes['/api/machines/machine_remote/proxy/api/ui-layout'] = json({});
  routes['/api/machines/machine_remote/proxy/api/docs-registry'] = json([]);
  routes['/api/machines/machine_remote/proxy/api/external-fleets'] = json({ fleets: [] });
  routes['/api/machines/machine_remote/proxy/api/settings/power'] = json({ available: false });
  routes['/api/machines/machine_remote/proxy/api/aux/config'] = json({ providerId: 'configured' });
  routes['/api/machines/machine_remote/proxy/api/value'] = json({ target: 'remote' });
  routes['POST /api/auth/exchange'] = json({ ok: true });
  routes['/api/machines/machine_remote/proxy/api/download'] = {
    headers: { 'content-type': 'text/plain; charset=utf-8' },
    body: 'remote file contents',
  };
  routes['POST /api/auth/ws-ticket'] = ({ body }) => json({ ticket: 'fixture', path: JSON.parse(body).path });
  routes['POST /api/machines/machine_remote/ws-ticket'] = ({ body }) => json({
    ticket: 'scoped-fixture',
    path: JSON.parse(body).path.split('?')[0],
    proxyPath: '/ws/machines/machine_remote',
  });
  routes['POST /api/machines/machine_remote/proxy/api/aux/cancel'] = json({ ok: true });

  await withCdpHarness({ routes, locale: 'zh-CN', screenshotDir: path.join(os.tmpdir(), 'multicc-computers-qa') }, async page => {
    await page.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 840, deviceScaleFactor: 1, mobile: false });
    await page.navigate('/air');

    // 1. 入口电脑无 ?machine=：machine-scope.js 为 no-op，不改写入口图片，且控制台不再出现旧「多电脑」tab。
    assert.ok(await page.waitFor('document.getElementById("machine-rail") && !document.getElementById("machine-rail").hidden'));
    assert.equal(await page.evaluate('document.getElementById("console-view-machines")'), null, '控制台不再套娃展示多电脑 tab');
    const plainImg = await page.evaluate(`(async () => {
      const img = document.createElement('img'); img.setAttribute('src', '/api/entry-only?probe=1');
      document.body.append(img); await new Promise(resolve => setTimeout(resolve, 50));
      img.remove();
      return img.getAttribute('src');
    })()`);
    assert.equal(plainImg, '/api/entry-only?probe=1');

    // 2. 左侧极窄电脑轨道 Rail 展示本机 + 远程电脑，并预热显示远程运行角标。
    assert.ok(await page.waitFor('document.querySelectorAll("#machine-rail .machine-rail-item").length === 2'));
    assert.equal(await page.evaluate('document.documentElement.dataset.machineRail'), 'on');
    assert.equal(await page.evaluate('Math.round(document.getElementById("machine-rail").getBoundingClientRect().width)'), 58);
    assert.ok(await page.waitFor('document.querySelector(\'#machine-rail [data-machine-id="machine_remote"] .machine-rail-badge\')?.textContent === "1"'),
      'rail shows live running badge for remote computer');
    assert.equal(await page.evaluate('document.getElementById("machine-scope-chip").hidden'), true, 'entry host stays clean without remote chip');

    // 3. 在入口侧写一条同键草稿，随后点击 Rail 的远程电脑整壳切换（不再套 .machine-frame iframe）。
    await page.evaluate(`localStorage.setItem('air:draft:same-id', 'entry draft')`);
    await page.evaluate(`document.querySelector('#machine-rail [data-machine-id="machine_remote"]').click()`);
    assert.ok(await page.waitFor('window.MultiCCMachineScope?.id === "machine_remote" && document.getElementById("sidebar")?.textContent.includes("远程目录")'),
      'clicking remote rail item opens full Air shell with remote sidebar');
    assert.equal(await page.evaluate('document.querySelector(".machine-frame")'), null, 'no nested machine-frame iframe');
    assert.equal(await page.evaluate('getComputedStyle(document.getElementById("sidebar")).display !== "none"'), true, 'remote computer keeps full sidebar');
    assert.equal(await page.evaluate('document.getElementById("machine-target-banner")'), null, 'Air shell uses rail + header chip instead of sticky banner');
    assert.equal(await page.evaluate('document.getElementById("machine-scope-chip").hidden'), false, 'header shows remote computer chip');
    assert.ok((await page.evaluate('document.getElementById("machine-scope-chip").textContent')).includes('工作电脑'));

    // 4. 在远程顶层页中，Rail 仍能直连入口 /api/machines（不被错误代理成 403）并高亮当前远程电脑。
    assert.ok(await page.waitFor('document.querySelectorAll("#machine-rail .machine-rail-item").length === 2'));
    assert.equal(await page.evaluate('document.querySelector(\'#machine-rail [data-machine-id="machine_remote"]\').getAttribute("aria-current")'), 'true');
    assert.equal(page.requests.some(r => r.path === '/api/machines/machine_remote/proxy/api/machines'), false,
      'entry /api/machines must never be proxied onto remote computer');

    // 5. 严格核对 machine-scope.js 在远程顶层页中的代理与隔离不变式。
    await page.evaluate(`const save = document.createElement('button'); save.id = 'target-save-probe'; save.textContent = '保存'; document.body.append(save);`);
    assert.ok(await page.waitFor('document.getElementById("target-save-probe")?.textContent === "保存到 工作电脑"'));
    await page.evaluate(`document.getElementById("target-save-probe")?.remove()`);
    const terminalLink = await page.evaluate(`window.MultiCCMachineScope.navigation('/?id=remote-terminal')`);
    assert.equal(new URL(terminalLink).searchParams.get('machine'), 'machine_remote');
    assert.equal(await page.evaluate(`window.MultiCCMachineScope.navigation('/artifacts/example/report.html')`), 'https://remote.example/artifacts/example/report.html');

    const scoped = await page.evaluate(`(async () => {
      localStorage.setItem('air:draft:same-id', 'remote draft');
      const response = await fetch('/api/value');
      const socket = await multiccWsUrl('ws://' + location.host + '/ws/chat?session=same-id');
      const sharedSocket = await multiccWsUrl('ws://' + location.host + '/ws/chat?session=same-id&share=fixture&token=entry-token');
      const img = document.createElement('img');
      img.setAttribute('src', '/api/download?path=%2Ftmp%2Fa.png&inline=1&token=entry-token');
      const staticImg = document.createElement('img');
      staticImg.setAttribute('src', '/icons/logo.png');
      const poster = document.createElement('video');
      poster.setAttribute('poster', '/api/download?path=%2Ftmp%2Fposter.png&inline=1');
      document.body.append(img, staticImg, poster);
      await new Promise(resolve => setTimeout(resolve, 80));
      const beacon = navigator.sendBeacon('/api/aux/cancel', new Blob(['{"id":"x"}'], { type: 'application/json' }));
      const nested = document.createElement('iframe');
      nested.srcdoc = '<script src="/machine-scope.js"></script>';
      document.body.append(nested);
      const nestedRoot = await new Promise(resolve => { nested.onload = () => resolve(nested.contentWindow.MultiCCMachineScope.rootWindow() === window); });
      const out = {
        value: await response.json(),
        remoteDraft: localStorage.getItem('air:draft:same-id'),
        socket, sharedSocket,
        img: img.getAttribute('src'),
        staticImg: staticImg.getAttribute('src'),
        poster: poster.getAttribute('poster'),
        beacon, nestedRoot,
      };
      img.remove(); staticImg.remove(); poster.remove(); nested.remove();
      return out;
    })()`);
    assert.deepEqual(scoped.value, { target: 'remote' });
    assert.equal(scoped.remoteDraft, 'remote draft');
    assert.equal(new URL(scoped.socket).pathname, '/ws/machines/machine_remote');
    assert.equal(new URL(scoped.sharedSocket).pathname, '/ws/machines/machine_remote');
    assert.equal(new URL(scoped.sharedSocket).searchParams.has('share'), false);
    assert.equal(new URL(scoped.sharedSocket).searchParams.has('token'), false);
    const ticketPaths = page.requests.filter(r => r.path === '/api/machines/machine_remote/ws-ticket').map(r => JSON.parse(r.body).path);
    assert.ok(ticketPaths.length >= 2, `expected scoped ws-ticket calls, got ${ticketPaths.length}`);
    for (const ticketPath of ticketPaths) assert.equal(/[?&](?:share|token)=/.test(ticketPath), false, `ticket path kept a credential: ${ticketPath}`);
    assert.equal(new URL(scoped.img).pathname, '/api/machines/machine_remote/proxy/api/download');
    assert.equal(new URL(scoped.img).searchParams.has('token'), false);
    assert.equal(new URL(scoped.img).searchParams.get('inline'), '1');
    assert.equal(scoped.staticImg, '/icons/logo.png');
    assert.equal(new URL(scoped.poster).pathname, '/api/machines/machine_remote/proxy/api/download');
    assert.equal(scoped.beacon, true);
    assert.equal(scoped.nestedRoot, true);
    assert.ok(page.requests.some(r => r.path === '/api/machines/machine_remote/proxy/api/value'));
    assert.ok(!page.requests.some(r => r.path === '/api/value'));
    assert.ok(page.requests.some(r => r.path === '/api/machines/machine_remote/proxy/api/aux/cancel'));
    assert.ok(!page.requests.some(r => r.path === '/api/aux/cancel'));

    // 6. 管理弹窗（含访问授权）在远程页同样可正常打开与读取入口授权。
    await page.evaluate('document.getElementById("machine-rail-manage").click()');
    assert.ok(await page.waitFor('document.getElementById("machine-manager-dialog")?.open === true'));
    await page.evaluate(`[...document.querySelectorAll("#machine-manager-dialog .machine-toolbar button")][1].click()`);
    assert.ok(await page.waitFor('document.getElementById("machine-manager-dialog").textContent.includes("办公室电脑")'),
      'manager dialog reads entry computer grants even from a remote computer page');
    await page.evaluate('document.getElementById("machine-manager-dialog").close()');

    // 7. 移动端（390px）：隐藏左侧 Rail，展示顶部横向电脑胶囊条且无水平溢出。
    await page.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
    assert.ok(await page.waitFor('innerWidth === 390'));
    assert.equal(await page.evaluate('getComputedStyle(document.getElementById("machine-rail")).display'), 'none');
    assert.equal(await page.evaluate('getComputedStyle(document.getElementById("machine-mobile-strip")).display'), 'flex');
    assert.ok(await page.evaluate('document.documentElement.scrollWidth <= innerWidth'), '390px mobile strip must not overflow horizontally');
    await page.screenshot('machines-rail-mobile');

    // 8. 点击本机胶囊切回入口电脑，且本机 localStorage 草稿完好无损。
    await page.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 840, deviceScaleFactor: 1, mobile: false });
    await page.evaluate(`document.querySelector('#machine-rail [data-machine-id="machine_entry"]').click()`);
    assert.ok(await page.waitFor('!window.MultiCCMachineScope && document.getElementById("sidebar")?.textContent.includes("入口目录")'),
      'clicking entry machine returns to local Air shell');
    assert.equal(await page.evaluate(`localStorage.getItem('air:draft:same-id')`), 'entry draft', 'entry storage stayed isolated from remote writes');

    // 9. 单电脑模式（0 台远程电脑）：Rail 隐藏（0px 零干扰），设置中心「电脑」分组提供添加入口。
    remoteMachines = [];
    await page.navigate('/air?view=settings');
    assert.ok(await page.waitFor('document.getElementById("machine-rail")?.hidden === true'));
    assert.equal(await page.evaluate('document.documentElement.dataset.machineRail || ""'), '');
    await page.evaluate(`document.querySelector('[data-category="airSettingsComputer"]')?.click()`);
    assert.ok(await page.waitFor('document.getElementById("air-settings-machines-card")'), 'settings exposes computers card for first-time pairing');
    await page.evaluate('document.getElementById("air-settings-machines-card").click()');
    assert.ok(await page.waitFor('document.getElementById("machine-manager-dialog")?.open === true'));
    await page.evaluate('document.getElementById("machine-manager-dialog").close()');

    // 10. 远程附件下载链路仍严格走目标机器代理。
    remoteMachines = [{ id: 'machine_remote', name: '工作电脑', local: false, origin: 'https://remote.example' }];
    const entryDownloads = page.requests.filter(r => r.path === '/api/download').length;
    await page.navigate('/air?machine=machine_remote&machineName=工作电脑&machineDownload=%2Ftmp%2Freport.txt&inline=1&token=fixture-token');
    assert.ok(await page.waitFor('document.body.textContent.includes("remote file contents")'));
    const download = await page.evaluate('location.href');
    assert.equal(new URL(download).pathname, '/api/machines/machine_remote/proxy/api/download');
    assert.equal(new URL(download).searchParams.has('token'), false);
    assert.equal(page.requests.filter(r => r.path === '/api/download').length, entryDownloads);
  });
});
