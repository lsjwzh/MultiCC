'use strict';

// Beginner-friendly, multi-host Git push / remote setup / sync wizard for Air.
// Supports GitHub, GitLab (cloud & self-hosted), Gitee, Bitbucket, Codeup, CNB,
// GitCode, Azure DevOps, and arbitrary custom self-hosted HTTP(S)/SSH Git servers.
(function initAirGitPush(root) {
  if (!root || !root.document) return;
  const document = root.document;

  const el = (tag, text, className) => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text != null) node.textContent = text;
    return node;
  };

  const button = (text, onclick, className = '') => {
    const btn = el('button', text, className);
    btn.type = 'button';
    if (onclick) btn.onclick = onclick;
    return btn;
  };

  /** Synchronously close and detach any open Git push/remote modal so
   *  dialog-to-dialog transitions (e.g. Push -> Change Remote -> Push) are never
   *  blocked by HTMLDialogElement's async `close` event. */
  function dismissDialog(dialog) {
    if (!dialog) return;
    if (typeof dialog._cleanup === 'function') {
      try { dialog._cleanup(); } catch (_) {}
      dialog._cleanup = null;
    }
    if (dialog.open && typeof dialog.close === 'function') dialog.close();
    dialog.remove();
  }

  function clearExistingDialogs() {
    for (const existing of [...document.querySelectorAll('.git-push-dialog')]) {
      dismissDialog(existing);
    }
  }

  function hostDisplay(remote) {
    if (!remote) return '';
    const repoSlug = [remote.owner, remote.repo].filter(Boolean).join('/');
    if (remote.providerLabel && repoSlug) return `${remote.providerLabel} · ${repoSlug}`;
    if (remote.host && repoSlug) return `${remote.host}/${repoSlug}`;
    return remote.url || remote.host || remote.name || '';
  }

  function authBadge(remote, t) {
    if (!remote) return el('span', t('airGitAuthUnknown'), 'git-push-badge is-neutral');
    if (remote.protocol === 'local') return el('span', t('airGitAuthLocal'), 'git-push-badge is-neutral');
    if (remote.protocol === 'ssh') return el('span', t('airGitAuthSsh'), 'git-push-badge is-neutral');
    if (remote.hasSavedCredential) {
      const who = remote.savedAccountLogin ? `@${remote.savedAccountLogin}` : (remote.savedUsername || '');
      return el('span', t('airGitAuthConnected', { who: who || remote.providerLabel }), 'git-push-badge is-ok');
    }
    return el('span', t('airGitAuthSystemOrNone'), 'git-push-badge is-warn');
  }

  function techDetails(rawError, t) {
    if (!rawError) return null;
    const details = el('details', null, 'git-push-details');
    details.append(el('summary', t('airGitTechDetails')), el('pre', String(rawError)));
    return details;
  }

  /** Build the inline multi-host Token / Password connect form (for ANY HTTP(S) Git host). */
  function buildCredentialForm({ remote, api, t, onSaved, onCancel, primaryLabel }) {
    const form = el('div', null, 'git-push-form');
    const providerLabel = remote?.providerLabel || remote?.host || 'Git';
    const originKey = remote?.originKey || '';

    if (remote?.tokenUrl) {
      const link = el('a', t('airGitOpenTokenPage', { provider: providerLabel }), 'git-push-link');
      link.href = remote.tokenUrl;
      link.target = '_blank';
      link.rel = 'noopener noreferrer';
      form.append(link);
    } else {
      form.append(el('p', t('airGitCustomTokenHint', { host: remote?.host || originKey || 'Git' })));
    }

    const originInput = el('input');
    originInput.type = 'text';
    originInput.value = originKey || remote?.url || '';
    originInput.placeholder = 'https://git.example.com';
    originInput.autocomplete = 'off';
    originInput.spellcheck = false;
    if (!originKey) {
      const originLabel = el('label', null, 'git-push-field');
      originLabel.append(el('span', t('airGitCredHostLabel')), originInput);
      form.append(originLabel);
    }

    const userInput = el('input');
    userInput.type = 'text';
    userInput.autocomplete = 'username';
    userInput.spellcheck = false;
    userInput.value = remote?.savedUsername || remote?.urlUsername || remote?.defaultUsername || '';
    userInput.placeholder = remote?.defaultUsername || t('airGitCredUserPlaceholder', { provider: providerLabel });
    const userLabel = el('label', null, 'git-push-field');
    userLabel.append(
      el('span', remote?.requiresUsername ? t('airGitCredUserRequired') : t('airGitCredUserOptional')),
      userInput,
    );
    if (!remote?.requiresUsername && remote?.defaultUsername) {
      userLabel.append(el('small', t('airGitCredUserAutoHint', { user: remote.defaultUsername })));
    }

    const tokenInput = el('input');
    tokenInput.type = 'password';
    tokenInput.autocomplete = 'new-password';
    tokenInput.spellcheck = false;
    tokenInput.placeholder = t('airGitCredTokenPlaceholder');
    const tokenLabel = el('label', null, 'git-push-field');
    tokenLabel.append(el('span', t('airGitCredTokenLabel')), tokenInput);

    const statusLine = el('div', '', 'git-push-inline-status');
    const actions = el('div', null, 'git-push-actions');
    const submitBtn = button(primaryLabel || t('airGitSaveAndRetry'), async () => {
      const targetOrigin = (originInput.value || originKey).trim();
      const username = userInput.value.trim();
      const token = tokenInput.value.trim();
      if (!targetOrigin) { statusLine.textContent = t('airGitCredHostRequired'); return; }
      if (remote?.requiresUsername && !username) {
        statusLine.textContent = t('airGitCredUserMissing', { provider: providerLabel });
        userInput.focus();
        return;
      }
      if (!token) { statusLine.textContent = t('airGitCredTokenMissing'); tokenInput.focus(); return; }
      submitBtn.disabled = true;
      statusLine.className = 'git-push-inline-status';
      statusLine.textContent = t('airAdminSaving');
      try {
        await api('/api/git/credentials', {
          originKey: targetOrigin,
          username,
          token,
          note: providerLabel,
        });
        tokenInput.value = '';
        await onSaved();
      } catch (err) {
        statusLine.textContent = err.message || String(err);
        submitBtn.disabled = false;
      }
    }, 'primary');
    if (onCancel) actions.append(button(t('cancel'), onCancel));
    actions.append(submitBtn);

    for (const input of [originInput, userInput, tokenInput]) {
      input.onkeydown = e => { if (e.key === 'Enter') { e.preventDefault(); submitBtn.click(); } };
    }
    form.append(userLabel, tokenLabel, statusLine, actions);
    return { form, focus: () => (remote?.requiresUsername && !userInput.value ? userInput : tokenInput).focus() };
  }

  /** Start & poll GitHub OAuth Device Flow inside a container. */
  function mountGithubDeviceFlow({ hostEl, api, t, onAuthorized, onError }) {
    let cancelled = false;
    let timer = null;
    const stop = () => { cancelled = true; if (timer) clearTimeout(timer); };
    hostEl.replaceChildren(el('p', t('airGitDeviceStarting')));
    (async () => {
      try {
        const started = await api('/api/git/auth/github/device/start', {});
        if (cancelled) return;
        const box = el('div', null, 'git-push-device-box');
        box.append(
          el('p', t('airGitDeviceInstruction')),
          el('div', started.userCode || '', 'git-push-device-code'),
        );
        const statusEl = el('p', t('airGitDeviceWaiting'));
        const row = el('div', null, 'git-push-actions');
        const openBtn = button(t('airGitDeviceCopyAndOpen'), () => {
          if (started.userCode && navigator.clipboard?.writeText) {
            navigator.clipboard.writeText(started.userCode).catch(() => {});
          }
          root.open(started.verificationUri || 'https://github.com/login/device', '_blank', 'noopener,noreferrer');
        }, 'primary');
        row.append(openBtn);
        box.append(row, statusEl);
        hostEl.replaceChildren(box);

        let intervalMs = Math.max(5, Number(started.interval) || 5) * 1000;
        const poll = async () => {
          if (cancelled) return;
          try {
            const res = await api('/api/git/auth/github/device/poll', { deviceCode: started.deviceCode });
            if (cancelled) return;
            if (res.status === 'authorized') {
              statusEl.textContent = t('airGitDeviceAuthorized');
              await onAuthorized(res.credential);
              return;
            }
            if (res.status === 'slow_down') {
              intervalMs += 5000;
              timer = setTimeout(poll, intervalMs);
              return;
            }
            if (res.status === 'pending') {
              timer = setTimeout(poll, intervalMs);
              return;
            }
            statusEl.textContent = res.error || t('airGitDeviceFailed');
            if (onError) onError(res.error || t('airGitDeviceFailed'));
          } catch (err) {
            if (!cancelled && onError) onError(err.message || String(err));
          }
        };
        timer = setTimeout(poll, intervalMs);
      } catch (err) {
        if (!cancelled) {
          hostEl.replaceChildren(el('p', err.message || String(err), 'git-push-inline-status'));
          if (onError) onError(err.message || String(err));
        }
      }
    })();
    return stop;
  }

  /** Upgraded Push Dialog with preflight remote status + structured error recovery. */
  async function openPushDialog({ dirId, dirName, status, api, t, notice, reload, onAskAi }) {
    if (!dirId) return;
    clearExistingDialogs();
    const dialog = el('dialog', null, 'git-push-dialog');
    const shell = el('div', null, 'git-push-shell');
    const head = el('div', null, 'git-push-head');
    const titleWrap = el('div');
    titleWrap.append(el('span', dirName || t('airGitPushTitle'), 'eyebrow'), el('h2', t('airGitPushTitle')));
    const closeBtn = button('×', () => dismissDialog(dialog), 'git-push-close');
    closeBtn.setAttribute('aria-label', t('close'));
    head.append(titleWrap, closeBtn);
    const body = el('div', null, 'git-push-body');
    shell.append(head, body);
    dialog.append(shell);
    document.body.append(dialog);

    let stopDeviceFlow = null;
    dialog._cleanup = () => { if (stopDeviceFlow) { stopDeviceFlow(); stopDeviceFlow = null; } };
    dialog.onclose = () => dismissDialog(dialog);
    dialog.showModal();

    let info = null;
    body.replaceChildren(el('p', t('airGitReading')));
    try {
      info = await api(`/api/directories/${encodeURIComponent(dirId)}/push-info`);
    } catch (_) {
      info = { pushState: status || {}, remote: null, githubDeviceFlowAvailable: false };
    }
    if (!dialog.isConnected) return;

    const pushState = info.pushState || {};
    if (pushState.hasRemote === false) {
      dismissDialog(dialog);
      return openRemoteDialog({ dirId, dirName, api, t, notice, reload, onAskAi });
    }

    const renderConfirm = (errorPayload = null) => {
      if (stopDeviceFlow) { stopDeviceFlow(); stopDeviceFlow = null; }
      body.replaceChildren();
      const remote = errorPayload?.remote || info.remote;
      const ahead = pushState.ahead ?? status?.ahead ?? 0;
      const branch = pushState.branch || status?.branch || t('airGitCurrentBranch');
      const upstream = pushState.upstream || status?.upstream || `${pushState.remote || 'origin'}/${pushState.remoteBranch || branch}`;

      const summary = el('div', null, 'git-push-summary');
      const row1 = el('div', null, 'git-push-summary-row');
      row1.append(el('span', hostDisplay(remote) || upstream, 'git-push-target'), authBadge(remote, t));
      const row2 = el('div', null, 'git-push-summary-row');
      row2.append(el('small', t('airGitPushBody', { branch, ahead, upstream })));
      summary.append(row1, row2);
      body.append(summary);

      const doPush = async () => {
        body.querySelectorAll('button').forEach(b => { b.disabled = true; });
        try {
          const result = await api(`/api/directories/${encodeURIComponent(dirId)}/push`, {});
          dialog.close();
          notice(result.pushed
            ? t('airGitPushed', { n: result.before?.ahead ?? ahead, upstream })
            : t('airGitNoPendingPush'));
          if (reload) await reload();
        } catch (cause) {
          // Refresh push-info in case credentials or remote changed.
          try { info = await api(`/api/directories/${encodeURIComponent(dirId)}/push-info`); } catch (_) {}
          if (dialog.isConnected) renderConfirm(cause);
        }
      };

      if (!errorPayload) {
        const actions = el('div', null, 'git-push-actions');
        actions.append(
          button(t('airGitChangeRemote'), () => {
            dismissDialog(dialog);
            void openRemoteDialog({ dirId, dirName, api, t, notice, reload, onAskAi });
          }),
          button(t('cancel'), () => dismissDialog(dialog)),
          button(t('airGitPushConfirm', { n: ahead || 1 }), doPush, 'primary'),
        );
        body.append(actions);
        return;
      }

      const code = errorPayload.code || 'git_unknown';
      const rawError = errorPayload.rawError || errorPayload.message || '';
      const callout = el('section', null, `git-push-callout${code === 'git_remote_ahead' ? ' is-warn' : ''}`);
      const providerLabel = remote?.providerLabel || remote?.host || 'Git';

      if (code === 'git_auth_required') {
        if (remote?.protocol === 'ssh') {
          callout.append(
            el('h3', t('airGitErrSshTitle', { provider: providerLabel })),
            el('p', t('airGitErrSshDesc', { host: remote.host || providerLabel })),
          );
          const sshActions = el('div', null, 'git-push-actions is-start');
          if (remote.httpsEquivalentUrl) {
            const switchBtn = button(t('airGitSwitchToHttps'), async () => {
              switchBtn.disabled = true;
              try {
                await api(`/api/directories/${encodeURIComponent(dirId)}/remote`, {
                  action: 'set',
                  name: remote.name || 'origin',
                  url: remote.httpsEquivalentUrl,
                });
                info = await api(`/api/directories/${encodeURIComponent(dirId)}/push-info`);
                renderConfirm({
                  code: 'git_auth_required',
                  rawError: t('airGitSwitchedToHttpsHint'),
                  remote: info.remote,
                });
              } catch (err) {
                notice(err.message || String(err));
                switchBtn.disabled = false;
              }
            }, 'primary');
            sshActions.append(switchBtn);
          }
          sshActions.append(button(t('retry'), doPush));
          callout.append(sshActions);
        } else {
          callout.append(
            el('h3', t('airGitErrAuthTitle', { provider: providerLabel })),
            el('p', t('airGitErrAuthDesc', { host: remote?.host || providerLabel })),
          );
          if (remote?.supportsDeviceFlow) {
            const deviceArea = el('div');
            const deviceBtn = button(t('airGitDeviceLoginBtn'), () => {
              stopDeviceFlow = mountGithubDeviceFlow({
                hostEl: deviceArea,
                api,
                t,
                onAuthorized: async () => { await doPush(); },
              });
            }, 'primary');
            deviceArea.append(deviceBtn);
            callout.append(deviceArea);
          }
          const built = buildCredentialForm({
            remote,
            api,
            t,
            primaryLabel: t('airGitSaveAndRetry'),
            onSaved: doPush,
            onCancel: () => dialog.close(),
          });
          callout.append(built.form);
          setTimeout(() => built.focus(), 20);
        }
      } else if (code === 'git_remote_ahead') {
        callout.append(
          el('h3', t('airGitErrAheadTitle')),
          el('p', t('airGitErrAheadDesc')),
        );
        const syncStatus = el('div', '', 'git-push-inline-status');
        const syncActions = el('div', null, 'git-push-actions is-start');
        const syncBtn = button(t('airGitSyncAndRetry'), async () => {
          syncBtn.disabled = true;
          syncStatus.textContent = t('airGitSyncing');
          try {
            await api(`/api/directories/${encodeURIComponent(dirId)}/sync`, {});
            await doPush();
          } catch (syncErr) {
            if (dialog.isConnected) renderConfirm(syncErr);
          }
        }, 'primary');
        syncActions.append(syncBtn, button(t('cancel'), () => dialog.close()));
        callout.append(syncStatus, syncActions);
      } else if (code === 'git_sync_conflict') {
        callout.append(
          el('h3', t('airGitErrConflictTitle')),
          el('p', t('airGitErrConflictDesc')),
        );
        const files = Array.isArray(errorPayload.conflictFiles) ? errorPayload.conflictFiles : [];
        if (files.length) {
          const ul = el('ul', null, 'git-push-conflicts');
          for (const f of files.slice(0, 12)) ul.append(el('li', f));
          callout.append(ul);
        }
        const actions = el('div', null, 'git-push-actions is-start');
        if (typeof onAskAi === 'function') {
          actions.append(button(t('airGitAskAiConflict'), () => {
            const fileList = files.length ? `（涉及文件：${files.join(', ')}）` : '';
            dialog.close();
            onAskAi(t('airGitAskAiConflictPrompt', { files: fileList }));
          }, 'primary'));
        }
        actions.append(button(t('close'), () => dialog.close()));
        callout.append(actions);
      } else if (code === 'git_permission_denied') {
        callout.append(
          el('h3', t('airGitErrPermTitle', { provider: providerLabel })),
          el('p', t('airGitErrPermDesc', { target: hostDisplay(remote) || providerLabel })),
        );
        const built = buildCredentialForm({
          remote,
          api,
          t,
          primaryLabel: t('airGitUpdateCredAndRetry'),
          onSaved: doPush,
          onCancel: () => dialog.close(),
        });
        callout.append(built.form);
      } else if (code === 'git_repo_not_found') {
        callout.append(
          el('h3', t('airGitErrNotFoundTitle')),
          el('p', t('airGitErrNotFoundDesc')),
        );
        const actions = el('div', null, 'git-push-actions is-start');
        actions.append(
          button(t('airGitChangeRemote'), () => {
            dismissDialog(dialog);
            void openRemoteDialog({ dirId, dirName, api, t, notice, reload, onAskAi });
          }, 'primary'),
          button(t('retry'), doPush),
        );
        callout.append(actions);
      } else if (code === 'git_network_error') {
        callout.append(
          el('h3', t('airGitErrNetworkTitle', { host: remote?.host || 'Git' })),
          el('p', t('airGitErrNetworkDesc')),
        );
        const actions = el('div', null, 'git-push-actions is-start');
        actions.append(button(t('retry'), doPush, 'primary'), button(t('cancel'), () => dialog.close()));
        callout.append(actions);
      } else {
        callout.append(
          el('h3', t('airGitErrGenericTitle')),
          el('p', rawError || t('airGitErrGenericDesc')),
        );
        const actions = el('div', null, 'git-push-actions is-start');
        actions.append(button(t('retry'), doPush, 'primary'), button(t('cancel'), () => dialog.close()));
        callout.append(actions);
      }

      const details = techDetails(rawError, t);
      if (details) callout.append(details);
      body.append(callout);
    };

    renderConfirm();
  }

  /** Remote setup dialog: bind ANY Git URL OR create repo on connected GitHub/GitLab/Gitee. */
  async function openRemoteDialog({ dirId, dirName, api, t, notice, reload, onAskAi }) {
    if (!dirId) return;
    clearExistingDialogs();
    const dialog = el('dialog', null, 'git-push-dialog');
    const shell = el('div', null, 'git-push-shell');
    const head = el('div', null, 'git-push-head');
    const titleWrap = el('div');
    titleWrap.append(el('span', dirName || t('airGitRemoteTitle'), 'eyebrow'), el('h2', t('airGitRemoteTitle')));
    const closeBtn = button('×', () => dismissDialog(dialog), 'git-push-close');
    closeBtn.setAttribute('aria-label', t('close'));
    head.append(titleWrap, closeBtn);
    const body = el('div', null, 'git-push-body');
    shell.append(head, body);
    dialog.append(shell);
    document.body.append(dialog);
    dialog.onclose = () => dismissDialog(dialog);
    dialog.showModal();

    body.replaceChildren(el('p', t('airGitReading')));
    let info;
    try {
      info = await api(`/api/directories/${encodeURIComponent(dirId)}/push-info`);
    } catch (err) {
      body.replaceChildren(el('p', err.message || String(err), 'git-push-inline-status'));
      return;
    }
    if (!dialog.isConnected) return;

    const creatable = Array.isArray(info.creatableHosts) ? info.creatableHosts : [];
    let activeTab = 'bind';

    const paint = () => {
      body.replaceChildren();
      const tabs = el('div', null, 'git-push-tabs');
      const bindTab = button(t('airGitRemoteTabBind'), () => { activeTab = 'bind'; paint(); },
        `git-push-tab${activeTab === 'bind' ? ' is-active' : ''}`);
      const createTab = button(t('airGitRemoteTabCreate'), () => { activeTab = 'create'; paint(); },
        `git-push-tab${activeTab === 'create' ? ' is-active' : ''}`);
      tabs.append(bindTab, createTab);
      body.append(tabs);

      if (activeTab === 'bind') {
        const form = el('div', null, 'git-push-form');
        form.append(el('p', t('airGitRemoteBindHint')));
        const urlInput = el('input');
        urlInput.type = 'text';
        urlInput.value = info.remote?.url || '';
        urlInput.placeholder = 'https://github.com/user/repo.git  /  https://gitlab.com/...  /  https://gitee.com/...';
        urlInput.autocomplete = 'off';
        urlInput.spellcheck = false;
        const urlField = el('label', null, 'git-push-field');
        urlField.append(el('span', t('airGitRemoteUrlLabel')), urlInput);

        const pushNow = el('input');
        pushNow.type = 'checkbox';
        pushNow.checked = true;
        const pushCheck = el('label', null, 'git-push-check');
        pushCheck.append(pushNow, el('span', t('airGitRemotePushAfter')));

        const statusLine = el('div', '', 'git-push-inline-status');
        const actions = el('div', null, 'git-push-actions');
        const saveBtn = button(t('airGitRemoteBindSubmit'), async () => {
          const url = urlInput.value.trim();
          if (!url) { statusLine.textContent = t('airGitRemoteUrlRequired'); urlInput.focus(); return; }
          saveBtn.disabled = true;
          statusLine.textContent = t('airAdminSaving');
          try {
            await api(`/api/directories/${encodeURIComponent(dirId)}/remote`, {
              action: 'set',
              name: info.remote?.name || 'origin',
              url,
            });
            if (reload) await reload();
            if (pushNow.checked) {
              dismissDialog(dialog);
              void openPushDialog({ dirId, dirName, status: null, api, t, notice, reload, onAskAi });
            } else {
              dismissDialog(dialog);
              notice(t('airGitRemoteSaved'));
            }
          } catch (err) {
            statusLine.textContent = err.message || String(err);
            saveBtn.disabled = false;
          }
        }, 'primary');
        actions.append(button(t('cancel'), () => dialog.close()), saveBtn);
        form.append(urlField, pushCheck, statusLine, actions);
        body.append(form);
        urlInput.focus();
      } else {
        const form = el('div', null, 'git-push-form');
        if (!creatable.length) {
          const box = el('div', null, 'git-push-callout is-info');
          box.append(
            el('h3', t('airGitCreateNeedAccountTitle')),
            el('p', t('airGitCreateNeedAccountDesc')),
          );
          const presetSelect = el('select');
          for (const p of (info.presets || []).filter(item => item.supportsRepoCreate)) {
            const opt = el('option', `${p.label} (${p.host})`);
            opt.value = p.originKey;
            presetSelect.append(opt);
          }
          const pickField = el('label', null, 'git-push-field');
          pickField.append(el('span', t('airGitCredPlatformLabel')), presetSelect);
          const formHost = el('div');
          const mountForm = () => {
            const selected = (info.presets || []).find(p => p.originKey === presetSelect.value);
            const built = buildCredentialForm({
              remote: selected,
              api,
              t,
              primaryLabel: t('airGitCredSaveAndContinue'),
              onSaved: async () => {
                info = await api(`/api/directories/${encodeURIComponent(dirId)}/push-info`);
                creatable.splice(0, creatable.length, ...(info.creatableHosts || []));
                paint();
              },
            });
            formHost.replaceChildren(built.form);
          };
          presetSelect.onchange = mountForm;
          box.append(pickField, formHost);
          mountForm();
          body.append(box);
          return;
        }
        const hostSelect = el('select');
        for (const cred of creatable) {
          const label = `${cred.providerLabel} (${cred.host})${cred.accountLogin ? ` · @${cred.accountLogin}` : ''}`;
          const opt = el('option', label);
          opt.value = cred.originKey;
          hostSelect.append(opt);
        }
        const hostField = el('label', null, 'git-push-field');
        hostField.append(el('span', t('airGitCreateHostLabel')), hostSelect);

        const defaultRepoName = (dirName || 'my-project').replace(/[^A-Za-z0-9._-]+/g, '-').replace(/^-+|-+$/g, '') || 'my-project';
        const nameInput = el('input');
        nameInput.type = 'text';
        nameInput.value = defaultRepoName;
        const nameField = el('label', null, 'git-push-field');
        nameField.append(el('span', t('airGitCreateNameLabel')), nameInput);

        const descInput = el('input');
        descInput.type = 'text';
        const descField = el('label', null, 'git-push-field');
        descField.append(el('span', t('airGitCreateDescLabel')), descInput);

        const privCheckInput = el('input');
        privCheckInput.type = 'checkbox';
        privCheckInput.checked = true;
        const privCheck = el('label', null, 'git-push-check');
        privCheck.append(privCheckInput, el('span', t('airGitCreatePrivateLabel')));

        const statusLine = el('div', '', 'git-push-inline-status');
        const actions = el('div', null, 'git-push-actions');
        const createBtn = button(t('airGitCreateAndPush'), async () => {
          const repoName = nameInput.value.trim();
          if (!repoName) { statusLine.textContent = t('airGitCreateNameRequired'); nameInput.focus(); return; }
          createBtn.disabled = true;
          statusLine.textContent = t('airGitCreatingRepo');
          try {
            await api(`/api/directories/${encodeURIComponent(dirId)}/remote`, {
              action: 'create',
              originKey: hostSelect.value,
              repoName,
              private: privCheckInput.checked,
              description: descInput.value.trim(),
            });
            if (reload) await reload();
            dismissDialog(dialog);
            void openPushDialog({ dirId, dirName, status: null, api, t, notice, reload, onAskAi });
          } catch (err) {
            statusLine.textContent = err.message || String(err);
            createBtn.disabled = false;
          }
        }, 'primary');
        actions.append(button(t('cancel'), () => dialog.close()), createBtn);
        form.append(hostField, nameField, descField, privCheck, statusLine, actions);
        body.append(form);
        nameInput.focus();
      }
    };

    paint();
  }

  /** Enhance the directory Git brief bar with remote setup / sync actions for beginners. */
  function enhanceActions({ dirId, dirName, status, actions, api, t, notice, reload, onAskAi }) {
    if (!dirId || !actions || !status) return;
    if (!status.upstream) {
      actions.append(button(t('airGitConnectRemote'), () => {
        void openRemoteDialog({ dirId, dirName, api, t, notice, reload, onAskAi });
      }, 'subtle'));
    } else if (status.behind > 0) {
      const syncBtn = button(t('airGitSyncRemote'), async () => {
        syncBtn.disabled = true;
        syncBtn.textContent = t('airGitSyncing');
        try {
          await api(`/api/directories/${encodeURIComponent(dirId)}/sync`, {});
          notice(t('airGitSynced'));
          if (reload) await reload();
        } catch (err) {
          syncBtn.disabled = false;
          syncBtn.textContent = t('airGitSyncRemote');
          void openPushDialog({ dirId, dirName, status, api, t, notice, reload, onAskAi });
        }
      }, 'subtle');
      actions.append(syncBtn);
    }
  }

  root.MultiCCAirGitPush = {
    openPushDialog,
    openRemoteDialog,
    enhanceActions,
    buildCredentialForm,
    mountGithubDeviceFlow,
  };
})(window);
