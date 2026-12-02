'use strict';

// Browser-level coverage for the in-chat CLI switch and the missing-CLI guard.
// The per-CLI model/effort/agent controls moved to the Air run-config sheet
// (public/run-config.js); the old #model-btn dialog is gone.
// No model turns are sent; fake executable paths make availability deterministic.

const { spawn } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const puppeteer = require('puppeteer');
const { assertTestDir } = require('../src/native/binding').appPaths;
const { waitServerReady } = require('./helpers/wait-server-ready');

const ROOT = path.join(__dirname, '..');

// The directory/session clusters are answered by the Rust front door
// (native/gateway/src/app/directory_routes.rs), so an isolated host has to start
// the real gateway with server.js as its child instead of bare node.
function gatewayBinary() {
  const addon = process.env.MULTICC_RUST_ADDON
    || path.join(process.env.MULTICC_RUST_PREBUILT_DIR || path.join(ROOT, 'native', 'prebuilt'),
      `${process.platform}-${process.arch}`, 'multicc_core.node');
  return path.join(path.dirname(addon),
    process.platform === 'win32' ? 'multicc-gateway.exe' : 'multicc-gateway');
}

const PORT = 3995;
const BASE = `http://127.0.0.1:${PORT}`;
const TOKEN = 'cli-specific-ui-test';
const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'mcc-cli-ui-'));
const dataRoot = assertTestDir(path.join(tmpRoot, 'data'));
const project = path.join(tmpRoot, 'project');
const missingZcode = path.join(tmpRoot, 'missing-zcode');
fs.mkdirSync(project, { recursive: true });
fs.mkdirSync(dataRoot, { recursive: true });

let server;
let browser;
let dirId;
let stderr = '';

async function api(method, route, body) {
  const response = await fetch(BASE + route, {
    method,
    headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${TOKEN}` },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const raw = await response.text();
  let data;
  try { data = JSON.parse(raw); } catch (_) { data = raw; }
  if (!response.ok) throw new Error(`${method} ${route}: HTTP ${response.status} ${raw}`);
  return data;
}

async function waitForServer() {
  await waitServerReady(BASE, { attempts: 60, intervalMs: 200, child: server,
    output: () => stderr, message: 'isolated server did not start' });
}

async function clickElement(page, selector) {
  const clicked = await page.evaluate(sel => {
    const element = document.querySelector(sel);
    if (!element) return false;
    element.click();
    return true;
  }, selector);
  if (!clicked) throw new Error(`missing clickable element: ${selector}`);
}

async function stopServer() {
  if (!server) return;
  const exited = new Promise(resolve => server.once('exit', resolve));
  try { server.kill('SIGTERM'); } catch (_) {}
  await Promise.race([exited, new Promise(resolve => setTimeout(resolve, 2000))]);
  if (server.exitCode === null) try { server.kill('SIGKILL'); } catch (_) {}
  server = null;
}

async function cleanup() {
  try { if (browser) await browser.close(); } catch (_) {}
  browser = null;
  try { if (dirId) await api('DELETE', `/api/directories/${dirId}?force=1`); } catch (_) {}
  await stopServer();
  assertTestDir(tmpRoot);
  try { fs.rmSync(tmpRoot, { recursive: true, force: true }); } catch (_) {}
}

(async () => {
  server = spawn(gatewayBinary(), ['serve', '--cwd', ROOT, '--node', process.execPath, 'server.js'], {
    cwd: ROOT,
    env: {
      ...process.env,
      PORT: String(PORT), ACCESS_TOKEN: TOKEN,
      MULTICC_DATA_DIR: dataRoot,
      CLAUDE_CMD: '/usr/bin/true', CODEX_CMD: '/usr/bin/true', OPENCODE_CMD: '/usr/bin/true',
      // ZCODE_ENGINE 优先于 ZCODE_CMD 且引擎候选含真实 /Applications 路径——
      // 不显式指向缺失路径，测试就会依赖本机是否装了 ZCode 桌面版（不可移植）。
      ZCODE_ENGINE: missingZcode, ZCODE_CMD: missingZcode, QODER_CMD: '/usr/bin/true',
    },
    stdio: ['ignore', 'ignore', 'pipe'],
  });
  server.stderr.on('data', chunk => { stderr = (stderr + chunk).slice(-3000); });
  await waitForServer();

  const directory = await api('POST', '/api/directories', { name: 'CLI UI', path: project });
  dirId = directory.id;
  const session = await api('POST', `/api/directories/${dirId}/sessions`, {
    cli: 'opencode', kind: 'chat', effort: 'high', agent: 'build',
  });

  for (const [route, body, okStatuses] of [
    [`/api/directories/${dirId}/sessions`, { cli: 'gemini', kind: 'terminal' }, [200, 201]],
    [`/api/sessions/${session.id}/switch-cli`, { cli: 'gemini' }, [200]],
  ]) {
    const result = await fetch(BASE + route, { method: 'POST',
      headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${TOKEN}` },
      body: JSON.stringify(body),
    });
    if (!okStatuses.includes(result.status)) throw new Error(`Gemini rejected by ${route}: ${result.status}`);
  }

  browser = await puppeteer.launch({
    headless: 'new',
    args: ['--no-sandbox', '--disable-setuid-sandbox'],
  });
  const page = await browser.newPage();
  // Bare /chat.html is the task-entry placeholder (src/routes/static-assets.js);
  // the real chat document only renders with air=1 plus a task or session.
  const chatUrl = `${BASE}/chat.html?air=1&session=${encodeURIComponent(session.id)}&token=${encodeURIComponent(TOKEN)}`;
  await page.goto(chatUrl, { waitUntil: 'domcontentloaded', timeout: 20000 });

  await page.waitForFunction(() => document.querySelector('#cli-btn')?.textContent.includes('OpenCode'),
    { polling: 100, timeout: 10000 });

  console.log('  checking missing CLI guard');
  await clickElement(page, '#cli-btn');
  await page.waitForFunction(() => [...document.querySelectorAll('option')].some(option => option.value === 'zcode'),
    { polling: 100 });
  const cliOptions = await page.evaluate(() => [...document.querySelectorAll('option')].map(item => item.value));
  if (!cliOptions.includes('agy') || !cliOptions.includes('gemini')) {
    throw new Error(`missing Antigravity/Gemini choices: ${JSON.stringify(cliOptions)}`);
  }
  const zcodeOption = await page.evaluate(() => {
    const option = [...document.querySelectorAll('option')].find(item => item.value === 'zcode');
    return { disabled: option?.disabled, text: option?.textContent || '' };
  });
  // 未安装必须可见（"· 未安装"文案）。disabled 取决于 install hooks：有 hooks
  // 时未安装也可选（选中触发安装引导），无 hooks 才禁用（chat-live-ui.js:689）。
  if (!zcodeOption.text.includes('未安装')) {
    throw new Error(`missing CLI was not labelled uninstalled: ${JSON.stringify(zcodeOption)}`);
  }
  await page.evaluate(() => [...document.querySelectorAll('button')].find(button => button.textContent === '取消')?.click());

  console.log('CLI switch UI and missing-CLI guard passed');
  await cleanup();
})().catch(async error => {
  console.error(error);
  await cleanup();
  process.exitCode = 1;
});
