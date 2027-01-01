'use strict';

// MultiCC desktop shell — Electron main process.
//
// Electron hosts the existing MultiCC web app and supervises the local Rust
// backend. Packaged builds load the executable and web assets from app-server
// in Resources. The window loads the loopback backend and its local splash
// and error pages.

const { app, BrowserWindow, Menu, shell, screen, dialog } = require('electron');
const fs = require('fs');
const path = require('path');
const childProcess = require('child_process');

const { shellPages, withinDirectory, windowSize, fitBounds } = require('./lib/window-layout');
const { desktopPorts, selectPort } = require('./lib/port-chooser');
const {
  resolveDesktopEnv, buildChildEnv, readEnvValues, resolveListenerHosts, ensureWritableDirs, gatewayLaunch,
} = require('./lib/desktop-env');
const { createBackendSupervisor } = require('./lib/backend-supervisor');
const { reclaimOrphan } = require('./lib/orphan-reclaim');
const { createDesktopUpdater, resolveInstallTarget } = require('./lib/desktop-updater');

// ── Single instance ─────────────────────────────────────────────────────────
if (process.platform === 'win32') app.setAppUserModelId('io.github.lsjwzh.multicc');
const gotLock = app.requestSingleInstanceLock();
if (!gotLock) {
  app.quit();
} else {
  app.on('second-instance', () => {
    if (!mainWindow || mainWindow.isDestroyed() || isQuitting) return;
    if (mainWindow.isMinimized()) mainWindow.restore();
    mainWindow.show();
    mainWindow.focus();
  });
}

// ── Globals ─────────────────────────────────────────────────────────────────
let mainWindow = null;
let supervisor = null;
let desktopEnv = null;
let supervisorLog = null;
let isQuitting = false;
let startingNewRun = false;
let currentOrigin = null;
let desktopUpdater = null;

function logLine(...args) {
  const text = args.map(a => (typeof a === 'string' ? a : JSON.stringify(a))).join(' ');
  console.log(`[desktop] ${text}`);
  if (supervisorLog) { try { supervisorLog.write(`${new Date().toISOString()} ${text}\n`); } catch (_) {} }
}

// ── Desktop self-update ─────────────────────────────────────────────────────
// The program the user installed and this process runs from: the .app on
// macOS, the install directory on Windows, the AppImage file on Linux. Only
// the shell knows it, which is why the swap happens here rather than on the
// server (which keeps refusing /api/update with DESKTOP_UPDATE_UNSUPPORTED).
function resolveAppBundlePath() {
  if (process.platform === 'darwin') return path.resolve(process.resourcesPath, '..', '..');
  if (process.platform === 'win32') return path.resolve(process.resourcesPath, '..');
  return process.env.APPIMAGE || path.resolve(process.resourcesPath, '..');
}

// Whether this build can install a new release over itself. A dev checkout
// (`electron .`) is not the shipped program, and a Linux .deb install has no
// in-place path, so both answer false and the web UI keeps its download-page
// fallback instead of walking the user into an update that cannot happen.
function desktopUpdateSupported() {
  if (!app.isPackaged) return false;
  const target = resolveInstallTarget({ platform: process.platform, bundlePath: resolveAppBundlePath(), env: process.env });
  return target.kind !== 'unsupported';
}

function createDesktopUpdaterInstance() {
  const workDir = path.join(app.getPath('userData'), 'update');
  fs.mkdirSync(workDir, { recursive: true });
  desktopUpdater = createDesktopUpdater({
    spawn: childProcess.spawn,
    platform: process.platform,
    arch: process.arch,
    currentVersion: app.getVersion(),
    bundlePath: resolveAppBundlePath(),
    workDir,
    appPid: process.pid,
    supported: desktopUpdateSupported(),
    logger: { log: logLine, error: logLine, warn: logLine },
    // Progress is what the web UI paints: a snapshot in the same shape
    // src/update-runner.js readUpdateStatus returns, so public/air-ops.js's
    // progress panel renders a desktop run unchanged.
    onProgress: (state) => {
      if (mainWindow && !mainWindow.isDestroyed()) mainWindow.webContents.send('desktop:update:progress', state);
    },
    // The installer script waits for this pid to disappear, then swaps the
    // bundle and reopens it; quitting here is what lets it proceed.
    onQuit: () => app.quit(),
  });
  return desktopUpdater;
}

// ── System language ─────────────────────────────────────────────────────────
// Windows exposes app.getLocale() only after ready. Forcing the pre-ready
// fallback into Chromium would lock the shell and web UI to English.
let systemLocale;
function readLocale() {
  try { return app.getLocale() || 'en-US'; } catch (_) { return 'en-US'; }
}
if (process.platform !== 'win32') {
  systemLocale = readLocale();
  app.commandLine.appendSwitch('lang', systemLocale);
}

// ── Window ──────────────────────────────────────────────────────────────────
const pages = shellPages(path.join(__dirname, 'assets'));
function showSplash() { loadPage(pages.splash({ lang: systemLocale })); }

function fitWindow() {
  const win = mainWindow;
  if (!win || win.isDestroyed() || win.isMinimized() || win.isFullScreen()) return;
  const bounds = win.getBounds();
  const { workArea } = screen.getDisplayMatching(bounds);
  const { minWidth, minHeight } = windowSize(workArea);
  win.setMinimumSize(minWidth, minHeight);
  if (!win.isMaximized()) win.setBounds(fitBounds(bounds, workArea));
}

function loadPage(url) {
  const win = mainWindow;
  if (!win || win.isDestroyed() || isQuitting) return;
  win.loadURL(url).catch(error => {
    // A fast startup can replace splash.html before its load has completed.
    if (error.code !== 'ERR_ABORTED' && !win.isDestroyed()) logLine(`page load failed: ${error.message}`);
  });
}

function createWindow() {
  const win = new BrowserWindow({
    ...windowSize(screen.getPrimaryDisplay().workArea),
    backgroundColor: '#101218',
    title: 'MultiCC',
    autoHideMenuBar: true,
    show: false,
    webPreferences: {
      preload: path.join(__dirname, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      devTools: !app.isPackaged,
    },
  });
  mainWindow = win;
  win.once('ready-to-show', () => { if (!win.isDestroyed() && !isQuitting) win.show(); });
  wireSecurity(win);
  win.on('closed', () => { if (mainWindow === win) mainWindow = null; });
  if (process.platform === 'win32') win.on('restore', fitWindow);
  showSplash();
  return win;
}

function isAllowedPage(url) {
  try {
    const parsed = new URL(url);
    if (parsed.protocol === 'file:') {
      // Only our own asset pages, never arbitrary disk files.
      return pages.allows(parsed);
    }
    if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
      return currentOrigin && parsed.origin === currentOrigin;
    }
    return false;
  } catch (_) { return false; }
}

function wireSecurity(win) {
  // Target=_blank and window.open: never open in-app; hand http(s) links to
  // the OS browser, deny everything else.
  win.webContents.setWindowOpenHandler(({ url }) => {
    try {
      const parsed = new URL(url);
      if (parsed.protocol === 'http:' || parsed.protocol === 'https:') shell.openExternal(url);
      else if (parsed.protocol === 'mailto:') shell.openExternal(url);
    } catch (_) {}
    return { action: 'deny' };
  });
  // Block navigation away from the two allowed local origins.
  for (const eventName of ['will-navigate', 'will-redirect']) {
    win.webContents.on(eventName, (event, url) => {
      if (!isAllowedPage(url)) event.preventDefault();
    });
  }
  // The voice composer captures audio in the renderer with getUserMedia. Keep
  // that one capability available for our own loopback page. All other web
  // permissions remain denied, and camera requests are never accepted.
  const isOwnMicrophoneRequest = (wc, permission, details = {}) => {
    if (permission !== 'media' || !isAllowedPage(wc?.getURL?.())) return false;
    const mediaTypes = Array.isArray(details.mediaTypes) ? details.mediaTypes : [];
    return mediaTypes.length === 0 || (mediaTypes.includes('audio') && !mediaTypes.includes('video'));
  };
  const permissionSession = win.webContents.session;
  permissionSession.setPermissionRequestHandler((wc, permission, callback, details) => {
    callback(isOwnMicrophoneRequest(wc, permission, details));
  });
  permissionSession.setPermissionCheckHandler((wc, permission, requestingOrigin, details) => {
    if (requestingOrigin && requestingOrigin !== currentOrigin) return false;
    return isOwnMicrophoneRequest(wc, permission, details);
  });
}

// ── Error page ──────────────────────────────────────────────────────────────
function showError(failure, origin) {
  if (isQuitting) return;
  currentOrigin = null;
  showingMigration = false;
  if (!mainWindow) createWindow();
  const params = new URLSearchParams({
    reason: (failure && failure.reason) || 'unknown',
    message: ((failure && failure.message) || '').slice(0, 500),
    // The backend's own last lines: the page is what a user (or a bug report,
    // or a catalog reviewer's screenshot) actually sees, so the reason a server
    // died belongs on it — a one-line "failed to start" leaves the only clue in
    // a log file on the user's disk.
    tail: ((failure && failure.tail) || '').slice(-2000),
    lang: systemLocale,
    logDir: desktopEnv ? desktopEnv.logsDir : '',
    dataDir: desktopEnv ? desktopEnv.dataRoot : '',
    origin: origin || '',
  });
  loadPage(pages.error(params));
}

// ── Supervisor phases ───────────────────────────────────────────────────────
// First boot after an upgrade converts the task database before serving; its
// stand-in answers with a self-refreshing progress page (shown once).
let showingMigration = false;
function handlePhase(phase, info) {
  if (isQuitting) return;
  if (phase === 'migrating') {
    currentOrigin = new URL(info.origin).origin;
    if (!showingMigration) loadPage(`${info.origin}/`);
    showingMigration = true;
  } else if (phase === 'ready') {
    showingMigration = false;
    currentOrigin = new URL(info.origin).origin;
    logLine(`backend ready at ${info.origin}`);
    loadPage(`${info.origin}/`);
  } else if (phase === 'failed') {
    logLine(`backend failed: ${info.reason}`);
    showError(info.failure, supervisor ? supervisor.getState().origin : null);
  } else if (phase === 'respawning') {
    logLine(`backend exited (code=${info.code} signal=${info.signal}); restarting…`);
    currentOrigin = null;
    showingMigration = false;
    showSplash();
  }
}

// ── Boot / retry ────────────────────────────────────────────────────────────
async function startBackend({ retry = false } = {}) {
  if (isQuitting || startingNewRun || (supervisor && supervisor.getState().state !== 'failed')) return;
  startingNewRun = true;
  try {
    if (retry) showSplash();
    if (supervisor) {
      await supervisor.stop();
      supervisor = null;
      if (isQuitting) return;
    }
    const reclaim = await reclaimOrphan({
      infoFile: desktopEnv.runtimeInfoFile,
      spawn: childProcess.spawn,
      logger: { log: logLine, error: logLine, warn: logLine },
    });
    if (isQuitting) return;
    if (reclaim.reason === 'unkillable') {
      showError({ reason: 'previous-backend', message: `PID ${reclaim.pid}` });
      return;
    }
    if (reclaim.reclaimed) logLine(`reclaimed previous backend (${reclaim.method})`);

    const launch = gatewayLaunch({ serverDir: desktopEnv.serverDir, packaged: app.isPackaged });

    // The same rule as the standalone launcher: an explicit port is used
    // verbatim and a taken one stops the start with a message; only an
    // unspecified port is allowed to walk forward from 3000. Without this the
    // desktop shell ignored PORT in its config and always started on the first
    // free port from 3000.
    const dotenv = readEnvValues(desktopEnv.envFile);
    const { startPort, pinnedPort } = desktopPorts(dotenv);
    const { bindHost, connectHost } = resolveListenerHosts({ baseEnv: process.env, dotenv });
    const port = await selectPort({ pinnedPort, startPort, host: bindHost });
    if (isQuitting) return;
    logLine(`starting backend on ${bindHost}:${port}${pinnedPort !== null ? ' (pinned)' : ''} (${launch.command})`);
    supervisor = createBackendSupervisor({
      spawn: childProcess.spawn,
      command: launch.command,
      args: launch.args,
      host: connectHost,
      resolveHost: () => resolveListenerHosts({
        baseEnv: process.env,
        dotenv: readEnvValues(desktopEnv.envFile),
      }).connectHost,
      buildEnv: ({ port: childPort }) => buildChildEnv({
        port: childPort,
        desktopEnv,
        // The gateway reads MULTICC_ENV_FILE on each launch.
        baseEnv: process.env,
        // Route desktop upgrades through Electron's bundle updater.
        desktopShell: true,
      }),
      logsDir: desktopEnv.logsDir,
      runtimeInfoFile: desktopEnv.runtimeInfoFile,
      logger: { log: logLine, error: logLine, warn: logLine },
      onPhase: handlePhase,
    });
    await supervisor.start({ port });
  } catch (error) {
    logLine(`startup failed: ${error.message}`);
    const reason = {
      GATEWAY_MISSING: 'missing-backend',
      EPORTUNAVAILABLE: 'port-in-use',
      EINVALIDPORT: 'invalid-port',
    }[error.code] || 'spawn-error';
    showError({ reason, message: error.message }, null);
  } finally {
    startingNewRun = false;
  }
}

async function stopEverything() {
  if (supervisor) {
    try { await supervisor.stop(); } catch (error) { logLine(`stop failed: ${error.message}`); }
    supervisor = null;
  }
  if (supervisorLog) { try { supervisorLog.end(); } catch (_) {} supervisorLog = null; }
}

// ── IPC from splash/error pages ─────────────────────────────────────────────
function wireIpc() {
  const { ipcMain } = require('electron');
  ipcMain.handle('desktop:version', () => app.getVersion());
  // Answer the preload's synchronous capability probe before any page loads:
  // the web UI uses it to decide between the in-app update flow and the
  // download-page fallback.
  ipcMain.on('desktop:update:supported', (event) => { event.returnValue = desktopUpdateSupported(); });
  ipcMain.handle('desktop:update:status', () => (desktopUpdater ? desktopUpdater.getState() : null));
  ipcMain.handle('desktop:update:start', async (_event, options) => {
    try {
      if (!desktopUpdater) createDesktopUpdaterInstance();
      const state = await desktopUpdater.start(options || {});
      return { ok: true, state };
    } catch (error) {
      logLine(`desktop update failed: ${error.message}`);
      return { ok: false, code: error.code || 'DESKTOP_UPDATE_FAILED', error: error.message, state: desktopUpdater ? desktopUpdater.getState() : null };
    }
  });
  ipcMain.on('desktop:retry', () => {
    startBackend({ retry: true });
  });
  async function openLocation(dir, logs = false) {
    try {
      await fs.promises.mkdir(dir, { recursive: true });
      let target = dir;
      if (logs) {
        const latest = (await fs.promises.readdir(dir)).filter(name => /^server-.*\.log$/.test(name)).sort().pop();
        if (latest) target = path.join(dir, latest);
      }
      const error = await shell.openPath(target);
      if (error) throw new Error(error);
    } catch (error) {
      dialog.showErrorBox('MultiCC', error.message);
    }
  }
  ipcMain.on('desktop:open-logs', () => openLocation(desktopEnv.logsDir, true));
  ipcMain.on('desktop:open-data', () => openLocation(desktopEnv.dataRoot));
  ipcMain.on('desktop:quit', () => app.quit());
  // Dialog bridge for the error page (kept out of the sandboxed renderer).
  ipcMain.handle('desktop:reveal', async (_event, targetPath) => {
    const allowed = [desktopEnv.logsDir, desktopEnv.dataRoot, desktopEnv.envFile, path.dirname(desktopEnv.envFile)];
    if (!allowed.some(root => withinDirectory(root, targetPath))) return false;
    await shell.showItemInFolder(path.resolve(targetPath));
    return true;
  });
}

// ── Lifecycle ───────────────────────────────────────────────────────────────
if (gotLock) {
  app.on('before-quit', (event) => {
    event.preventDefault();
    if (isQuitting) return;
    isQuitting = true;
    stopEverything().finally(() => app.exit(0));
  });

  app.whenReady().then(async () => {
    systemLocale ||= readLocale();
    desktopEnv = resolveDesktopEnv({
      isPackaged: app.isPackaged,
      resourcesPath: process.resourcesPath,
      userData: app.getPath('userData'),
    });
    ensureWritableDirs(desktopEnv);
    supervisorLog = fs.createWriteStream(path.join(desktopEnv.logsDir, 'supervisor.log'), { flags: 'a' });
    supervisorLog.on('error', error => {
      supervisorLog = null;
      console.warn(`[desktop] supervisor log unavailable: ${error.message}`);
    });
    logLine(`desktop shell starting (mode=${desktopEnv.mode}, app=${app.getVersion()}, electron=${process.versions.electron})`);

    // macOS keeps its application/edit menus (Cmd+C/V/Q depend on them);
    // elsewhere the bar stays hidden and Chromium handles in-page shortcuts.
    if (process.platform === 'darwin') {
      Menu.setApplicationMenu(Menu.buildFromTemplate([
        { role: 'appMenu' }, { role: 'editMenu' }, { role: 'windowMenu' },
      ]));
    } else {
      Menu.setApplicationMenu(null);
    }

    wireIpc();
    createWindow();
    if (process.platform === 'win32') {
      screen.on('display-removed', fitWindow);
      screen.on('display-metrics-changed', fitWindow);
    }
    app.on('activate', () => { if (!mainWindow && !isQuitting) createWindow(); });
    await startBackend();
  }).catch(error => {
    logLine(`desktop initialization failed: ${error.message}`);
    if (isQuitting) return;
    dialog.showErrorBox(/^zh/i.test(systemLocale) ? 'MultiCC 启动失败' : 'MultiCC failed to start', error.message);
    app.quit();
  });

  app.on('window-all-closed', () => app.quit());
}
