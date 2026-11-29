'use strict';

const { vendorLoginForCli } = require('../native/binding').getVendorLogin();
const { mergeCliAccountsPatch, sharedCliKeyAccountStore } = require('../native/binding').cliKeyAccounts;
const { mountAgyAccountRoutes } = require('./account-routes-host');

function assertDependencies(deps) {
  if (!deps || typeof deps !== 'object') throw new TypeError('[session-create] dependencies are required');
  if (!deps.directories || typeof deps.directories.get !== 'function') {
    throw new TypeError('[session-create] directories map is required');
  }
  for (const name of ['createSessionRecord', 'asyncHandler']) {
    if (typeof deps[name] !== 'function') throw new TypeError(`[session-create] ${name} is required`);
  }
  if (!deps.sessions || typeof deps.sessions.get !== 'function' || typeof deps.sessions.values !== 'function') {
    throw new TypeError('[session-create] sessions map is required');
  }
  return deps;
}

// Terminal sessions are embedded on the manage page (same mapping as
// public/manage-fleet-sharing.js sessionPageUrl for kind !== 'chat').
function terminalPageUrl(sessionId) {
  return `/?id=${encodeURIComponent(sessionId)}`;
}

function mountSessionCreateRoutes(app, rawDeps) {
  if (!app || typeof app.post !== 'function' || typeof app.put !== 'function') {
    throw new TypeError('[session-create] Express-compatible app is required');
  }
  const deps = assertDependencies(rawDeps);

  // One-click remedy surfaced by the chat UI when a vendor-auth CLI
  // (WorkBuddy/Qoder) fails with "authentication required": open a whitelisted
  // interactive login terminal in the same directory so the user can run the
  // vendor TUI's /login. Login terminals are one-shot — the previous one is
  // disposed so every click starts a new terminal (src/session/login-terminal.js).
  app.post('/api/sessions/:id/vendor-login-terminal', deps.asyncHandler(async (req, res) => {
    const source = deps.sessions.get(req.params.id);
    if (!source) return res.status(404).json({ error: 'session not found' });
    const spec = vendorLoginForCli(source.cli);
    if (!spec) {
      return res.status(400).json({ error: `cli ${source.cli || 'unknown'} does not use vendor terminal login` });
    }
    const dir = deps.directories.get(source.dirId);
    if (!dir) return res.status(404).json({ error: 'directory not found' });
    if (typeof deps.disposeLoginTerminal === 'function') await deps.disposeLoginTerminal(spec.loginFlow);
    const result = await deps.createSessionRecord({
      dir, cli: source.cli, kind: 'terminal',
      label: `${spec.label} 登录`,
      loginFlow: spec.loginFlow,
      persistence: 'required', persistenceSource: 'http.vendor-login-terminal',
    });
    if (!result.ok) return res.status(400).json({ error: result.error });
    return res.json({ ...result.session, url: terminalPageUrl(result.session.id) });
  }));

  app.put('/api/directories/:id/role-workers/:presetId', deps.asyncHandler(async (req, res) => {
    return res.status(410).json({ ok: false, code: 'role_sessions_retired',
      error: 'Roles are task attachments. Create a task, then attach its roles.', url: '/air' });
  }));

  app.post('/api/directories/:id/sessions', deps.asyncHandler(async (req, res) => {
    const dir = deps.directories.get(req.params.id);
    if (!dir) return res.status(404).json({ error: 'directory not found' });
    const cli = (req.body.cli || '').trim();
    const kind = (req.body.kind || '').trim();
    const label = (req.body.label || '').trim() || null;
    const model = (req.body.model || '').trim() || null;
    const preferences = {
      ...(req.body.claudeWorkflow !== undefined ? { claudeWorkflow: req.body.claudeWorkflow } : {}),
      ...(req.body.preferSubtasks !== undefined ? { preferSubtasks: req.body.preferSubtasks } : {}),
    };
    const effort = req.body.effort === undefined ? null : req.body.effort;
    const agent = req.body.agent === undefined ? null : req.body.agent;
    const provider = req.body.provider === undefined ? undefined : ((req.body.provider || '').trim() || '');
    const providerSelection = req.body.providerSelection;
    const rolePrompt = (req.body.rolePrompt || '').trim() || null;
    const experimentalMode = (req.body.experimentalMode || '').trim() || null;
    // undefined = 未指定 → 新 chat 会话吃该 CLI 家族的子任务默认线路；
    // null/''/{} = 明确不要子任务线路。两者必须保持可区分。
    const subagent = req.body.subagent;
    let cliAccounts;
    if (req.body.cliAccounts !== undefined) {
      const checked = mergeCliAccountsPatch(
        null,
        req.body.cliAccounts,
        deps.cliKeyAccounts || sharedCliKeyAccountStore(),
      );
      if (!checked.ok) return res.status(400).json({ error: checked.error });
      cliAccounts = checked.value;
    }
    if (kind === 'chat' && !experimentalMode && deps.createTask) {
      const result = await deps.createTask({ dirId: dir.id, title: label || '新任务', cli: cli || 'claude',
        ...(model ? { model } : {}), ...(provider === undefined ? {} : { provider }),
        ...(providerSelection === undefined ? {} : { providerSelection }),
        ...preferences, effort, agent, ...(rolePrompt ? { rolePrompt } : {}),
        ...(subagent === undefined ? {} : { subagent }),
        ...(cliAccounts ? { cliAccounts } : {}),
        clientMsgId: req.body.clientMsgId || require('node:crypto').randomUUID() });
      return res.json({ ...deps.getRecord(result.sessionId), taskId: result.taskId, url: result.url });
    }
    const result = await deps.createSessionRecord({
      dir, cli, kind, label, model, provider,
      ...(providerSelection === undefined ? {} : { providerSelection }),
      ...preferences, effort, agent, rolePrompt, experimentalMode,
      // 省略键 = 未指定（吃家族默认）；显式 null 必须作为 null 传下去。
      ...(subagent === undefined ? {} : { subagent }),
      ...(cliAccounts ? { cliAccounts } : {}),
      persistence: 'required', persistenceSource: 'http.create-session',
    });
    if (!result.ok) return res.status(400).json({ error: result.error });
    return res.json(result.session);
  }));

  // agy's per-account sign-in terminal: the public route is Rust-owned, this
  // mount only provides the PTY executor that the front door calls over the
  // session-routes host port. Mounted here rather than in server.js to keep
  // that file's ratcheted line budget untouched.
  mountAgyAccountRoutes(app, {
    directories: deps.directories,
    createSessionRecord: deps.createSessionRecord,
    disposeLoginTerminal: deps.disposeLoginTerminal,
    asyncHandler: deps.asyncHandler,
  });
}

module.exports = { mountSessionCreateRoutes };
