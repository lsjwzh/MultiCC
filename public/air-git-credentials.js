'use strict';

// Settings Center panel: Multi-host Git Remote Credentials (GitHub, GitLab, Gitee,
// Bitbucket, Codeup, CNB, GitCode, and any custom/self-hosted Git server).
(function initAirGitAuth(root) {
  if (!root || !root.document) return;
  const document = root.document;
  const el = id => document.getElementById(id);
  const make = (tag, text, className) => {
    const node = document.createElement(tag);
    if (text != null) node.textContent = text;
    if (className) node.className = className;
    return node;
  };

  let context = null;
  let state = { credentials: [], presets: [], githubDeviceFlowAvailable: false, githubClientId: '' };
  let stopDeviceFlow = null;

  function button(text, handler, className = '') {
    const node = make('button', text, className);
    node.type = 'button';
    node.onclick = handler;
    return node;
  }

  function field(labelText, control, hint = '') {
    const label = make('label', null, 'air-aux-field');
    label.append(make('span', labelText), control);
    if (hint) label.append(make('small', hint));
    return label;
  }

  function applyPreset(presetId) {
    const preset = state.presets.find(p => p.id === presetId) || state.presets[0];
    const originInput = el('air-gitauth-origin');
    const userInput = el('air-gitauth-user');
    const linkWrap = el('air-gitauth-token-link');
    if (!preset) return;
    if (originInput) {
      originInput.value = preset.originKey || '';
      originInput.placeholder = preset.originKey || 'https://git.company.com';
    }
    if (userInput) {
      userInput.value = preset.defaultUsername || '';
      userInput.placeholder = preset.defaultUsername || t('airGitCredUserPlaceholder', { provider: preset.label });
    }
    if (linkWrap) {
      linkWrap.replaceChildren();
      if (preset.tokenUrl) {
        const a = make('a', t('airGitOpenTokenPage', { provider: preset.label }), 'git-push-link');
        a.href = preset.tokenUrl;
        a.target = '_blank';
        a.rel = 'noopener noreferrer';
        linkWrap.append(a);
      } else {
        linkWrap.append(make('small', t('airGitCustomTokenHint', { host: 'Git' })));
      }
    }
  }

  function credRow(entry) {
    const card = make('article', null, 'air-git-cred-card');
    const copy = make('div', null, 'air-git-cred-copy');
    const head = make('div', null, 'air-git-cred-head');
    head.append(
      make('span', entry.providerLabel || entry.provider || 'Git', 'git-push-badge'),
      make('code', entry.originKey, 'air-git-cred-origin'),
    );
    if (entry.authType === 'oauth_device') {
      head.append(make('span', 'OAuth', 'git-push-badge is-ok'));
    }
    copy.append(head);
    const meta = [];
    if (entry.accountLogin) meta.push(`@${entry.accountLogin}`);
    if (entry.username) meta.push(`${t('airGitCredUserShort')}: ${entry.username}`);
    if (entry.note) meta.push(entry.note);
    if (entry.updatedAt) {
      const when = new Date(entry.updatedAt);
      if (!Number.isNaN(when.getTime())) meta.push(t('updatedAt', { time: when.toLocaleString(getLocale()) }));
    }
    if (meta.length) copy.append(make('small', meta.join(' · ')));

    const actions = make('div', null, 'air-git-cred-actions');
    actions.append(
      button(t('secretsEdit'), () => {
        const presetSel = el('air-gitauth-preset');
        if (presetSel) presetSel.value = state.presets.some(p => p.id === entry.provider) ? entry.provider : 'custom';
        const originInput = el('air-gitauth-origin');
        const userInput = el('air-gitauth-user');
        const tokenInput = el('air-gitauth-token');
        const noteInput = el('air-gitauth-note');
        if (originInput) originInput.value = entry.originKey || '';
        if (userInput) userInput.value = entry.username || '';
        if (tokenInput) tokenInput.value = '';
        if (noteInput) noteInput.value = entry.note || '';
        tokenInput?.focus();
      }),
      button(t('delete'), async () => {
        if (!root.confirm(t('airGitCredDeleteConfirm', { origin: entry.originKey }))) return;
        try {
          await context.api(`/api/git/credentials?originKey=${encodeURIComponent(entry.originKey)}`, undefined, 'DELETE');
          context.notice(t('airGitCredDeleted', { origin: entry.originKey }));
          await load();
        } catch (err) {
          context.notice(err.message || String(err));
        }
      }, 'danger'),
    );
    card.append(make('span', '🔐', 'air-secret-mark'), copy, actions);
    return card;
  }

  function paint() {
    const list = el('air-gitauth-list');
    const count = el('air-gitauth-count');
    const oauthInput = el('air-gitauth-oauth-id');
    const deviceWrap = el('air-gitauth-device-wrap');
    if (count) count.textContent = t('airAdminNItems', { n: state.credentials.length });
    if (oauthInput && !oauthInput.matches(':focus')) oauthInput.value = state.githubClientId || '';
    if (deviceWrap) {
      deviceWrap.hidden = !state.githubDeviceFlowAvailable;
    }
    if (!list) return;
    if (!state.credentials.length) {
      list.replaceChildren(make('p', t('airGitCredEmpty'), 'admin-empty'));
    } else {
      list.replaceChildren(...state.credentials.map(credRow));
    }
  }

  async function load() {
    const list = el('air-gitauth-list');
    if (list) list.replaceChildren(make('p', t('loading'), 'admin-empty'));
    try {
      const data = await context.api('/api/git/credentials');
      state = {
        credentials: Array.isArray(data.credentials) ? data.credentials : [],
        presets: Array.isArray(data.presets) ? data.presets : [],
        githubDeviceFlowAvailable: !!data.githubDeviceFlowAvailable,
        githubClientId: data.githubClientId || '',
      };
      const presetSel = el('air-gitauth-preset');
      if (presetSel && !presetSel.options.length && state.presets.length) {
        for (const p of state.presets) {
          const opt = make('option', p.host ? `${p.label} (${p.host})` : t('airGitCredPresetCustom'));
          opt.value = p.id;
          presetSel.append(opt);
        }
        applyPreset(presetSel.value);
      }
      paint();
    } catch (err) {
      if (list) list.replaceChildren(make('p', t('airAdminLoadFailed', { message: err.message }), 'admin-empty error'));
    }
  }

  async function save() {
    const origin = (el('air-gitauth-origin')?.value || '').trim();
    const username = (el('air-gitauth-user')?.value || '').trim();
    const token = (el('air-gitauth-token')?.value || '').trim();
    const note = (el('air-gitauth-note')?.value || '').trim();
    const status = el('air-gitauth-status');
    const submit = el('air-gitauth-save');
    if (!origin) { if (status) status.textContent = t('airGitCredHostRequired'); return; }
    if (!token) { if (status) status.textContent = t('airGitCredTokenMissing'); return; }
    if (submit) submit.disabled = true;
    if (status) status.textContent = t('airAdminSaving');
    try {
      await context.api('/api/git/credentials', { originKey: origin, username, token, note });
      if (el('air-gitauth-token')) el('air-gitauth-token').value = '';
      if (status) status.textContent = '';
      context.notice(t('airGitCredSaved', { origin }));
      await load();
    } catch (err) {
      if (status) status.textContent = err.message || String(err);
    } finally {
      if (submit) submit.disabled = false;
    }
  }

  function render(host, ctx) {
    context = ctx;
    if (stopDeviceFlow) { stopDeviceFlow(); stopDeviceFlow = null; }

    const formPanel = make('section', null, 'admin-panel');
    const head = make('div', null, 'admin-panel-head');
    const titleWrap = make('div');
    titleWrap.append(make('span', t('airAdminPanelGitAuth'), 'eyebrow'), make('h3', t('airGitCredAddTitle')));
    head.append(titleWrap, make('span', t('airGitCredSecurityHint'), 'admin-panel-note'));

    const presetSel = make('select');
    presetSel.id = 'air-gitauth-preset';
    presetSel.onchange = () => applyPreset(presetSel.value);

    const originInput = make('input');
    originInput.id = 'air-gitauth-origin';
    originInput.type = 'text';
    originInput.autocomplete = 'off';
    originInput.spellcheck = false;
    originInput.placeholder = 'https://github.com';

    const userInput = make('input');
    userInput.id = 'air-gitauth-user';
    userInput.type = 'text';
    userInput.autocomplete = 'username';
    userInput.spellcheck = false;

    const tokenInput = make('input');
    tokenInput.id = 'air-gitauth-token';
    tokenInput.type = 'password';
    tokenInput.autocomplete = 'new-password';
    tokenInput.spellcheck = false;

    const noteInput = make('input');
    noteInput.id = 'air-gitauth-note';
    noteInput.type = 'text';
    noteInput.autocomplete = 'off';

    const linkWrap = make('div');
    linkWrap.id = 'air-gitauth-token-link';

    const grid = make('div', null, 'air-git-cred-grid');
    grid.append(
      field(t('airGitCredPlatformLabel'), presetSel),
      field(t('airGitCredHostLabel'), originInput),
      field(t('airGitCredUserLabel'), userInput),
      field(t('airGitCredTokenLabel'), tokenInput),
      field(t('airGitCredNoteLabel'), noteInput),
    );

    const status = make('span', '', 'git-push-inline-status');
    status.id = 'air-gitauth-status';
    const saveBtn = button(t('save'), save, 'primary');
    saveBtn.id = 'air-gitauth-save';
    const foot = make('div', null, 'git-push-actions');
    foot.append(status, saveBtn);

    const deviceWrap = make('div');
    deviceWrap.id = 'air-gitauth-device-wrap';
    deviceWrap.hidden = true;
    const deviceHost = make('div');
    const deviceBtn = button(t('airGitDeviceLoginBtn'), () => {
      if (!root.MultiCCAirGitPush?.mountGithubDeviceFlow) return;
      stopDeviceFlow = root.MultiCCAirGitPush.mountGithubDeviceFlow({
        hostEl: deviceHost,
        api: context.api,
        t,
        onAuthorized: async () => {
          context.notice(t('airGitDeviceAuthorized'));
          await load();
        },
      });
    }, 'primary');
    deviceHost.append(deviceBtn);
    deviceWrap.append(deviceHost);

    formPanel.append(head, deviceWrap, grid, linkWrap, foot);

    const listPanel = make('section', null, 'admin-panel');
    const listHead = make('div', null, 'admin-panel-head');
    const listTitle = make('div');
    listTitle.append(make('span', t('airGitCredSavedEyebrow'), 'eyebrow'), make('h3', t('airGitCredSavedTitle')));
    const count = make('span', '', 'admin-panel-note');
    count.id = 'air-gitauth-count';
    listHead.append(listTitle, count);
    const list = make('div', null, 'air-secret-list');
    list.id = 'air-gitauth-list';
    listPanel.append(listHead, list);

    const advPanel = make('section', null, 'admin-panel');
    const advDetails = make('details', null, 'git-push-details');
    advDetails.append(make('summary', t('airGitOauthAdvancedTitle')));
    const advBody = make('div', null, 'git-push-form');
    advBody.style.marginTop = '10px';
    advBody.append(make('p', t('airGitOauthAdvancedDesc')));
    const oauthInput = make('input');
    oauthInput.id = 'air-gitauth-oauth-id';
    oauthInput.type = 'text';
    oauthInput.placeholder = 'Ov23li...';
    oauthInput.autocomplete = 'off';
    const oauthStatus = make('span', '', 'git-push-inline-status');
    const oauthSave = button(t('save'), async () => {
      oauthSave.disabled = true;
      try {
        await context.api('/api/git/auth/github/config', { githubClientId: oauthInput.value.trim() }, 'PUT');
        oauthStatus.className = 'git-push-inline-status is-ok';
        oauthStatus.textContent = t('airGitOauthSaved');
        await load();
      } catch (err) {
        oauthStatus.className = 'git-push-inline-status';
        oauthStatus.textContent = err.message || String(err);
      } finally {
        oauthSave.disabled = false;
      }
    });
    const oauthActions = make('div', null, 'git-push-actions');
    oauthActions.append(oauthStatus, oauthSave);
    advBody.append(field('GitHub OAuth App Client ID', oauthInput), oauthActions);
    advDetails.append(advBody);
    advPanel.append(advDetails);

    host.replaceChildren(formPanel, listPanel, advPanel);
    void load();
  }

  root.MultiCCAirGitAuth = { render };
})(window);
