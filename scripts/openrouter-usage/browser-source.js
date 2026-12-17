'use strict';

// Compatibility bridge to MultiCC's browser CLI. The service's existing data
// pipeline stays unchanged. Replace this Node adapter when refresh moves to Rust.
const { execFile } = require('node:child_process');
const { promisify } = require('node:util');
const path = require('node:path');
const os = require('node:os');
const { randomUUID } = require('node:crypto');
const execute = promisify(execFile);
const CHART_URL = 'https://en.macromicro.me/charts/148532/world-openrouter-token-usage';

// Runs inside the site's page: wait for its own completed data request. Never
// read authentication fields or manufacture an alternate request to the site.
function readChart() {
  if (typeof location !== 'undefined' && location.protocol === 'chrome-error:') {
    const text = (typeof document !== 'undefined' && document.body && document.body.innerText) || '';
    const match = text.match(/ERR_[A-Z0-9_]+/);
    return { error: '上游页面加载失败（' + (match ? match[0] : 'chrome-error') + '），请检查隔离环境出口节点' };
  }
  if (typeof document !== 'undefined') {
    const title = document.title || '';
    const text = (document.body && document.body.innerText) || '';
    if (/Attention Required!\s*\|\s*Cloudflare/i.test(title) || /Sorry,\s*you have been blocked/i.test(text)) {
      return { error: '上游页面被 Cloudflare 拦截（当前出口 IP 被拒），请切换住宅出口节点' };
    }
  }
  if (typeof App === 'undefined' || !App.data || !App.data['c:148532']) return null;
  const completed = performance.getEntriesByType('resource').some(entry => {
    const url = new URL(entry.name, location.href);
    return url.origin === location.origin && /^\/charts\/data\//.test(url.pathname) &&
      url.pathname.split('/').pop().split(',').includes('148532') && entry.responseEnd > 0;
  });
  if (!completed) return null;
  const chart = App.data['c:148532'];
  if (!Array.isArray(chart.series) || !chart.series.length) return null;
  const summary = chart.series.every(points => Array.isArray(points) && points.length <= 2);
  return { success: 1, historyCoverage: summary ? 'latest-two' : 'history',
    data: { 'c:148532': { info: chart.info, series: chart.series } } };
}

async function capture(browser, { now = Date.now, pause = ms => new Promise(resolve => setTimeout(resolve, ms)) } = {}) {
  let target;
  try {
    const opened = await browser(['open', CHART_URL, '--new-tab']);
    // The first --new-tab for an owner can return a navigation result without
    // targetId. Resolve it from the owner's current tab in that case.
    if (opened.targetId && opened.newTab) target = opened.targetId;
    else {
      const listed = await browser(['tabs']);
      const own = (listed.tabs || []).filter(tab => browser.owner && tab.current && tab.owner === browser.owner);
      if (own.length !== 1 || !own[0].id) throw new Error('浏览器没有创建独立的取数标签');
      target = own[0].id;
    }
    const deadline = now() + 45000;
    let previous = null;
    let latestTwoSince = null;
    while (now() < deadline) {
      let response;
      try {
        response = await browser(['eval', '(' + readChart.toString() + ')()', '--tab', target]);
      } catch (error) {
        // A newly opened background tab can navigate between open and eval.
        // Retry only the browser's transient navigation errors.
        if (!/context was destroyed|Cannot find context|Inspected target navigated|frame was detached/i.test(String(error.stderr || error.message))) throw error;
        previous = null;
        latestTwoSince = null;
        await pause(500);
        continue;
      }
      const value = response.value;
      if (value && value.error) throw new Error(value.error);
      if (value && value.success === 1) {
        const raw = JSON.stringify(value);
        if (value.historyCoverage === 'history') {
          if (raw === previous) return raw;
          previous = raw;
          latestTwoSince = null;
        } else {
          if (raw === previous) {
            if (latestTwoSince === null) latestTwoSince = now();
            if (now() - latestTwoSince >= 5000) return raw;
          } else {
            previous = raw;
            latestTwoSince = now();
          }
        }
      } else {
        previous = null;
        latestTwoSince = null;
      }
      await pause(500);
    }
    throw new Error('等待上游页面原生数据请求超时，已有数据保留');
  } finally {
    if (target) await browser(['close', target]).catch(() => {});
  }
}

async function ensureIsolationRunning(binary, profile) {
  const env = { ...process.env, MULTICC_SESSION_ID: 'openrouter-fetch-probe' };
  const probe = async () => {
    try {
      await execute(binary, ['tabs', '-p', profile, '--json'], { timeout: 20000, maxBuffer: 1024 * 1024, env });
      return true;
    } catch (error) {
      // Only an explicit "not running" verdict qualifies for auto-start; any
      // other probe failure must surface instead of masking the real cause.
      if (!/iso_not_running|is not running/i.test(String(error.stderr || error.message))) throw error;
      return false;
    }
  };
  if (await probe()) return;
  console.error('隔离环境未运行，自动启动：' + profile);
  await execute(binary, ['start', profile], { timeout: 120000, maxBuffer: 1024 * 1024, env });
  await new Promise(resolve => setTimeout(resolve, 3000));
  if (!(await probe())) throw new Error('隔离环境自动启动后仍不可达：' + profile);
}

async function main() {
  const binary = process.env.MULTICC_BROWSER_BIN || path.join(os.homedir(), '.agents/skills/multicc-browser/bin/mbrowser');
  const profile = process.env.OPENROUTER_BROWSER_PROFILE || 'iso:openrouter-usage';
  if (!/^iso:[A-Za-z0-9][A-Za-z0-9_-]*$/.test(profile)) throw new Error('必须指定隔离浏览器环境');
  await ensureIsolationRunning(binary, profile);
  // A private owner prevents a scheduled refresh from navigating or closing
  // tabs belonging to an interactive session or another concurrent refresh.
  const owner = 'openrouter-fetch-' + randomUUID();
  const browser = async args => {
    // mbrowser is a POSIX shell wrapper now (was a node script when this
    // bridge was written): execute it directly, never via process.execPath.
    const result = await execute(binary, [...args, '-p', profile, '--json'],
      { timeout: 40000, maxBuffer: 8 * 1024 * 1024, env: { ...process.env, MULTICC_SESSION_ID: owner } });
    return JSON.parse(result.stdout);
  };
  browser.owner = owner;
  process.stdout.write(await capture(browser));
}

if (require.main === module) main().catch(error => {
  const detail = String(error && (error.stderr || error.message) || error).trim().split('\n').pop();
  console.error('隔离浏览器取数失败：' + detail.slice(0, 400) + '；已有数据保留');
  process.exitCode = 1;
});
module.exports = { capture, readChart };
