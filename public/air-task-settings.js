(function () {
  'use strict';

  const node = (tag, text, className) => {
    const element = document.createElement(tag);
    if (text != null) element.textContent = text;
    if (className) element.className = className;
    return element;
  };

  // Some failures have exactly one command that repairs them. Rather than
  // printing it and hoping the user opens a terminal, render the button that
  // runs it — on macOS `xcode-select --install` only raises the system's own
  // "Install" dialog, so the click the user makes is still the deciding one.
  const FIX_ACTIONS = {
    'install-developer-tools': {
      label: () => t('airTaskSettingsInstallDevTools'),
      url: '/api/system/developer-tools/install',
      message: result => (result.status === 'already-installed'
        ? t('airTaskSettingsInstallDevToolsInstalled')
        : result.status === 'already-requested'
          ? t('airTaskSettingsInstallDevToolsPending')
          : t('airTaskSettingsInstallDevToolsRequested')),
      failure: () => t('airTaskSettingsInstallDevToolsFailed'),
    },
    // The faster way out of the same failure: MultiCC only needs git from the
    // tools, and install-git.sh fetches a portable one (no dialog, no sudo).
    // It is a background job on the server, so the button polls it and retries
    // the dialog once git works.
    'install-portable-git': {
      label: () => t('airTaskSettingsInstallPortableGit'),
      url: '/api/system/developer-tools/install-git',
      working: () => t('airTaskSettingsInstallPortableGitWorking'),
      poll: true,
      retryOnSuccess: true,
      message: () => t('airTaskSettingsInstallPortableGitDone'),
      failure: () => t('airTaskSettingsInstallPortableGitFailed'),
    },
    // macOS privacy cannot be granted programmatically — only the user, in
    // System Settings, can do it. The button opens the right pane and then
    // names the exact program to add, which is the part people get wrong.
    'open-disk-access': {
      label: () => t('airTaskSettingsOpenDiskAccess'),
      url: '/api/system/disk-access/open',
      working: () => t('airTaskSettingsOpenDiskAccessWorking'),
      message: () => t('airTaskSettingsOpenDiskAccessOpened'),
      failure: () => t('airTaskSettingsOpenDiskAccessFailed'),
      detail: async () => {
        const info = await request('/api/system/disk-access', undefined, 'GET');
        return info && info.target ? t('airTaskSettingsOpenDiskAccessTarget') + info.target : null;
      },
    },
    // None has a one-shot endpoint: installing git depends on the host's
    // package manager and on privileges the service may lack, and an unknown
    // git failure needs a look first. The button opens the ops terminal panel
    // (air-ops-terminal.js), which probes the host, pre-fills the next repair
    // and offers to retry this dialog once the environment is ready.
    'fix-git-missing': { label: () => t('airTaskSettingsFixGitMissing'), opensTerminal: true },
    'fix-git-identity': { label: () => t('airTaskSettingsFixGitIdentity'), opensTerminal: true },
    'open-ops-terminal': { label: () => t('airTaskSettingsOpenOpsTerminal'), opensTerminal: true },
  };

  // Remedies offered ahead of the named one, cheapest first.
  const FIX_ALTERNATIVES = { 'install-developer-tools': ['install-portable-git'] };

  // Follows a server job until it leaves "running", showing its last log line
  // (curl's progress bar included) so a 65 MB download does not look stuck.
  async function followJob(url, result, status, working) {
    while (result && result.state === 'running') {
      const line = String(result.logTail || '').split(/[\r\n]+/).map(l => l.trim()).filter(Boolean).pop();
      status.textContent = line ? `${working} ${line}` : working;
      await new Promise(resolve => setTimeout(resolve, 1500));
      result = await request(url, undefined, 'GET');
    }
    if (result && result.state === 'failed') {
      const tail = String(result.logTail || '').split(/[\r\n]+/).map(l => l.trim()).filter(Boolean).pop();
      throw new Error(result.error || tail || '');
    }
    return result;
  }

  function renderFix(container, fix, retry, context, note) {
    for (const alternative of FIX_ALTERNATIVES[fix] || []) renderFix(container, alternative, retry, context, note);
    const action = FIX_ACTIONS[fix];
    if (!action) return;
    if (action.opensTerminal) {
      const wrap = node('p', null, 'air-fix-action');
      const button = node('button', action.label());
      button.type = 'button';
      button.onclick = () => window.MultiCCAirOps?.open({ retry, context });
      wrap.append(button);
      container.append(wrap);
      return;
    }
    const wrap = node('p', null, 'air-fix-action');
    const button = node('button', action.label());
    button.type = 'button';
    const status = node('span', '', 'air-fix-status');
    const detail = node('code', '', 'air-fix-detail');
    if (note && note.fix === fix) {
      status.textContent = note.message || '';
      if (note.detail) detail.textContent = note.detail;
    }
    button.onclick = async () => {
      button.disabled = true;
      status.textContent = (action.working || (() => t('airTaskSettingsInstallDevToolsWorking')))();
      try {
        let result = await request(action.url, {});
        if (action.poll) result = await followJob(action.url, result, status, action.working());
        const message = action.message(result);
        status.textContent = message;
        if (action.retryOnSuccess && retry) {
          await retry({ fix, message });
          return;
        }
        // Best-effort: the action already succeeded, so a detail lookup that
        // fails must not turn it into a reported failure.
        if (action.detail) {
          try { detail.textContent = (await action.detail()) || ''; } catch { detail.textContent = ''; }
        }
      } catch (cause) {
        // Keep the button live: a headless launchd host cannot draw the system
        // dialog, and the user may want to retry after starting MultiCC from a
        // logged-in session.
        button.disabled = false;
        status.textContent = action.poll
          ? [action.failure(), cause.message].filter(Boolean).join(' — ')
          : cause.message || action.failure();
      }
    };
    wrap.append(button, status, detail);
    container.append(wrap);
  }

  // Any refusal the server explains can go to the AI Assistant's model, which
  // reads the host the way someone on SSH would and answers with commands for
  // the repair terminal (src/doctor/environment.js) — the fixed buttons above
  // only cover the failures that have one known remedy.
  function renderDiagnose(container, context, retry) {
    if (!window.MultiCCAirOps) return;
    const button = node('button', t('airTaskSettingsAiDiagnose'));
    button.type = 'button';
    button.title = t('airOpsDoctorPrivacy');
    button.onclick = () => window.MultiCCAirOps.open({ retry, context, diagnose: true });
    const row = container.querySelector('.air-fix-action');
    if (row) { row.firstElementChild.after(button); return; }
    const wrap = node('p', null, 'air-fix-action');
    wrap.append(button);
    container.append(wrap);
  }

  function dialog(title, build) {
    const d = node('dialog'), form = node('form'), error = node('p'), fixBox = node('div');
    error.setAttribute('role', 'alert');
    const cancel = node('button', t('airTaskSettingsCancel')), submit = node('button', t('airTaskSettingsSave'));
    cancel.type = 'button'; submit.className = 'primary';
    cancel.onclick = () => d.close(); form.append(node('h2', title));
    const save = build(form, d); form.append(error, fixBox, cancel, submit);
    const submitForm = async note => {
      submit.disabled = true; error.textContent = ''; fixBox.replaceChildren();
      try { await save(); d.close(); }
      catch (e) {
        error.textContent = e.message;
        const retry = nextNote => submitForm(nextNote);
        if (e.fix) renderFix(fixBox, e.fix, retry, e.diagnose, note);
        if (e.diagnose) renderDiagnose(fixBox, e.diagnose, retry);
      }
      finally { submit.disabled = false; }
    };
    form.onsubmit = event => { event.preventDefault(); return submitForm(null); };
    d.onclose = () => d.remove(); d.append(form); document.body.append(d); d.showModal();
  }

  function field(form, title, tag = 'input') {
    const label = node('label', title), input = node(tag);
    label.append(input); form.append(label); return input;
  }

  async function request(url, body, method = 'POST', signal) {
    const options = { method, headers: { Accept: 'application/json' } };
    if (signal) options.signal = signal;
    if (body !== undefined) {
      options.headers['Content-Type'] = 'application/json';
      options.body = JSON.stringify(body);
    }
    const response = await fetch(url, options);
    const raw = await response.text();
    let result = {};
    try { result = raw ? JSON.parse(raw) : {}; }
    catch (_) { throw new Error(t('airTaskSettingsBadResponse', { status: response.status })); }
    if (!response.ok || result.ok === false) {
      const failure = new Error(result.message || result.error || result.code || t('airTaskSettingsRequestFailed', { status: response.status }));
      // Server-named remedy (see src/directory/service.js). Carried on the Error
      // so the dialog can offer a button instead of prose the user must retype.
      if (result.fix) failure.fix = result.fix;
      failure.status = response.status;
      throw failure;
    }
    return result;
  }

  // A pending request can also mean a slow disk or link. Only name a refusal
  // when the host actually reported one. Opening the screen always takes a click.
  const FOLDER_HELP_DELAY = 3000;
  const accessDenied = error => error.fix === 'open-disk-access'
    || /EACCES|EPERM|permission denied|operation not permitted|access is denied|拒绝访问|没有权限|权限不足/i.test(error.message);

  function folderHelp(path, denied = false) {
    const help = node('div', null, 'air-folder-help');
    const computer = window.MultiCCMachineScope?.name || t('airTaskSettingsFolderHost');
    const message = node('p', t(denied ? 'airTaskSettingsFolderDenied' : 'airTaskSettingsFolderWait',
      { computer, path: path || '~' }));
    const screen = node('button', t('airTaskSettingsFolderControl'), 'primary');
    screen.type = 'button';
    screen.onclick = () => {
      if (!window.MultiCCRemoteScreen?.openMode || !window.MultiCCRemoteInput) {
        message.textContent = t('airTaskSettingsFolderScreenFailed', { computer });
        return;
      }
      window.MultiCCRemoteScreen.openMode('control');
    };
    help.append(message, screen);
    return help;
  }

  // Browses directories on the machine running MultiCC. A browser-native
  // directory picker would browse the phone/laptop viewing this page instead,
  // which is the wrong filesystem whenever Air is opened remotely.
  function attachFolderPicker(pathInput, nameInput, dialog) {
    const label = pathInput.closest('label');
    const row = node('div', null, 'air-path-row');
    const choose = node('button', t('airTaskSettingsBrowseFolders'));
    choose.type = 'button'; choose.setAttribute('aria-expanded', 'false');
    pathInput.replaceWith(row); row.append(pathInput, choose);

    const panel = node('div', null, 'air-folder-picker');
    panel.hidden = true;
    panel.setAttribute('role', 'group');
    panel.setAttribute('aria-label', t('airTaskSettingsBrowseFolders'));
    const location = node('code', '', 'air-folder-location');
    const up = node('button', t('airTaskSettingsFolderUp'));
    const use = node('button', t('airTaskSettingsUseFolder'), 'primary');
    up.type = use.type = 'button';
    const actions = node('div', null, 'air-folder-actions');
    actions.append(up, use);
    const bar = node('div', null, 'air-folder-bar');
    bar.append(location, actions);
    const list = node('div', null, 'air-folder-list');
    list.setAttribute('aria-live', 'polite');
    panel.append(bar, list);
    label.after(panel);

    let pending = null;
    let currentBase = '';
    let currentParent = null;
    const close = () => {
      pending?.abort();
      pending = null;
      panel.hidden = true;
      choose.setAttribute('aria-expanded', 'false');
    };
    dialog.addEventListener('close', close);
    pathInput.addEventListener('input', close);
    pathInput.form.addEventListener('submit', close);
    const browse = async (target, syncInput) => {
      pending?.abort();
      const controller = pending = new AbortController();
      const reload = node('button', t('airTaskSettingsRetry'));
      reload.type = 'button';
      reload.onclick = () => browse(target, syncInput);
      up.disabled = use.disabled = true;
      location.textContent = location.title = target || '~';
      list.replaceChildren(node('p', t('airTaskSettingsFoldersLoading'), 'air-folder-empty'));
      const slow = setTimeout(() => {
        if (controller !== pending) return;
        const help = folderHelp(target);
        help.append(reload);
        list.replaceChildren(help);
      }, FOLDER_HELP_DELAY);
      const deadline = setTimeout(() => controller.abort(), 90000);
      try {
        const result = await request(`/api/fs/list?path=${encodeURIComponent(target || '')}`, undefined, 'GET', controller.signal);
        if (controller !== pending) return;
        currentBase = result.base || '';
        currentParent = result.parent || null;
        location.textContent = currentBase;
        location.title = currentBase;
        up.disabled = !currentParent;
        use.disabled = !currentBase || result.selectable === false;
        if (syncInput && currentBase) pathInput.value = currentBase;
        list.replaceChildren();
        for (const entry of result.entries || []) {
          const button = node('button');
          button.type = 'button'; button.className = 'air-folder-entry';
          button.title = entry.path;
          button.append(node('span', '📁', 'air-folder-icon'), node('span', entry.name));
          button.onclick = () => browse(entry.path, true);
          list.append(button);
        }
        if (!list.children.length) {
          list.append(node('p', t('airTaskSettingsNoSubfolders'), 'air-folder-empty'));
        }
      } catch (error) {
        if (controller !== pending) return;
        currentBase = ''; currentParent = null;
        const timedOut = controller.signal.aborted;
        const reason = timedOut ? t('airTaskSettingsFolderTimeout') : t('airTaskSettingsFolderLoadFailed', { message: error.message });
        list.replaceChildren(node('p', reason, 'air-folder-error'));
        const denied = accessDenied(error);
        if (timedOut || denied) {
          const help = folderHelp(target, denied);
          help.append(reload);
          list.append(help);
        } else list.append(reload);
      } finally {
        clearTimeout(slow);
        clearTimeout(deadline);
        if (pending === controller) pending = null;
      }
    };

    choose.onclick = () => {
      if (!panel.hidden) { close(); return; }
      panel.hidden = false;
      choose.setAttribute('aria-expanded', 'true');
      browse(pathInput.value.trim(), false);
    };
    up.onclick = () => { if (currentParent) browse(currentParent, true); };
    use.onclick = () => {
      if (!currentBase) return;
      pathInput.value = currentBase;
      if (!nameInput.value.trim()) {
        const leaf = currentBase.split(/[\\/]/).filter(Boolean).pop();
        if (leaf) nameInput.value = leaf;
      }
      close();
      pathInput.focus();
    };
  }

  window.MultiCCAirSettings = {
    directory(onSaved, { example = false } = {}) {
      dialog(t('airTaskSettingsAddDirectory'), (form, modal) => {
        const name = field(form, t('airTaskSettingsName')), path = field(form, t('airTaskSettingsAbsolutePath')); name.required = path.required = true;
        name.maxLength = 100; path.placeholder = '/Users/you/projects/example';
        attachFolderPicker(path, name, modal);
        if (example) {
          name.value = t('airExampleProject');
          void request('/api/fs/list', undefined, 'GET').then(result => {
            if (result.base && !path.value) path.value = result.base.replace(/\/$/, '') + '/MultiCC-Example';
          }).catch(() => { path.placeholder = t('airTaskSettingsAbsolutePath'); });
        }
        const create = node('input'); create.type = 'checkbox'; create.checked = true;
        const createLabel = node('label', t('airTaskSettingsCreateIfMissing')); createLabel.prepend(create);
        form.append(createLabel);
        form.append(node('p', t('airTaskSettingsAddDirectoryNote')));
        const progress = node('div');
        progress.setAttribute('role', 'status');
        form.append(progress);
        let wait;
        modal.addEventListener('close', () => {
          clearTimeout(wait);
          window.MultiCCRemoteScreen?.close();
        });
        return async () => {
          let result;
          const target = path.value.trim();
          progress.replaceChildren();
          wait = setTimeout(() => progress.replaceChildren(folderHelp(target)), FOLDER_HELP_DELAY);
          try { result = await request('/api/directories', { name: name.value, path: target, create: create.checked }); }
          catch (e) {
            progress.replaceChildren();
            if (accessDenied(e)) progress.append(folderHelp(target, true));
            // Only a refusal the server explained is worth diagnosing; a lost
            // connection has no failure text to reason about.
            if (e.status) e.diagnose = { error: e.message, path: target, fix: e.fix || '' };
            throw e;
          } finally { clearTimeout(wait); }
          progress.replaceChildren();
          // Release control before onSaved can switch views or take the tab
          // into the background, where the dialog's close event may be delayed.
          if (modal.open) window.MultiCCRemoteScreen?.close();
          await onSaved(result);
        };
      });
    },
  };
})();
