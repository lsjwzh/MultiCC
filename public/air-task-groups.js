'use strict';

// Manual folders live on the connected server. Only selection stays local.
(function initTaskGroups(root) {
  const endpoint = '/api/air/groups';
  const KEY = 'air:task-folders';
  const PICK = 'air:task-folder-selection';

  function readFolders(raw) {
    try {
      const seen = new Set();
      return JSON.parse(raw || '[]').filter(f => typeof f?.id === 'string' && f.id && typeof f.name === 'string' && Array.isArray(f.ids))
        .map(f => ({ id: f.id, name: f.name, ids: f.ids.filter(id => typeof id === 'string' && !seen.has(id) && seen.add(id)) }));
    } catch (_) { return []; }
  }

  function move(folders, taskId, target) {
    if (target && !folders.some(f => f.id === target)) return folders;
    return folders.map(f => {
      const ids = f.ids.filter(id => id !== taskId);
      if (f.id === target) ids.unshift(taskId);
      return { ...f, ids };
    });
  }

  // Air snapshots hold only recent tasks and cached pages. Fetch missing
  // members of the selected folder in batches that fit one server page.
  async function fetchMembers(ids, api, current) {
    const rows = [];
    for (let i = 0; i < ids.length && current(); i += 50) {
      const batch = ids.slice(i, i + 50);
      const params = new URLSearchParams({ ids: batch.join(','), status: 'all', limit: '50' });
      const page = await api('/api/air/page?' + params);
      rows.push(...page.tasks.filter(task => batch.includes(task.id)));
    }
    return rows;
  }

  // AI suggestions come from the current machine. A personal assignment
  // always wins, even if an earlier model request finishes after the move.
  function topicFolders(result, folders, pendingLabel, liveTasks = [], deleted = []) {
    const taken = new Set(folders.flatMap(folder => folder.ids));
    for (const id of deleted) taken.add(id);
    const topics = new Map();
    function add(id, name, taskId) {
      if (taken.has(taskId)) return;
      taken.add(taskId);
      if (!topics.has(id)) topics.set(id, { id, name, ids: [] });
      topics.get(id).ids.push(taskId);
    }
    // The title and topic arrive together in the Air delta. Show both now,
    // unless custom clustering overrides inline topics.
    const overrideInline = result.overrideInline === true;
    for (const task of liveTasks) {
      if (task.status === 'archived') taken.add(task.id);
      else if (!overrideInline && task.aiTopic) add('topic:' + task.aiTopic.toLowerCase(), task.aiTopic, task.id);
    }
    for (const group of result.groups || []) {
      const id = 'topic:' + group.name.toLowerCase();
      for (const taskId of group.ids) add(id, group.name, taskId);
    }
    for (const taskId of result.ungrouped || []) add('topic:', pendingLabel, taskId);
    return [...topics.values()];
  }

  // Read cached topics first. Ask Aux for one batch at a time only while the
  // board is visible. Repaints, search and pagination do not start more jobs.
  function topicSync({ api, active, repaint, schedule = setTimeout }) {
    let result = { state: 'loading' };
    let current, requested, running = false, timer = null, lastRead = 0;
    function later(delay) {
      timer = schedule(() => { timer = null; sync(current); }, delay);
    }
    async function request(infer, body) {
      running = true;
      if (!infer) { requested = current; lastRead = Date.now(); }
      try {
        const next = await api('/api/air/topics', infer ? (body || {}) : undefined);
        if (next.state === 'busy') {
          later(3000);
          return;
        }
        if (!Array.isArray(next.groups) || !Array.isArray(next.ungrouped)) throw new Error('Invalid topic response');
        result = next;
      } catch (_) {
        result = { ...result, state: 'failed' };
      } finally {
        running = false;
      }
      if (result.state === 'pending') later(350);
      repaint();
    }
    function sync(revision) {
      current = revision;
      if (!active() || running || timer !== null || result.state === 'failed') return;
      if (result.state === 'pending') return request(true);
      if (result.state !== 'loading' && requested === current) return;
      const wait = lastRead + 15000 - Date.now();
      if (wait > 0) later(wait);
      else return request(false);
    }
    function refresh() {
      if (!active() || running || timer !== null) return;
      result = { ...result, state: 'loading' };
      void request(false);
      repaint();
    }
    function invalidate() {
      requested = undefined;
      lastRead = 0;
    }
    async function recluster(payload = {}) {
      if (running) return false;
      if (timer !== null) { clearTimeout(timer); timer = null; }
      result = { ...result, state: 'loading' };
      repaint();
      await request(true, { ...payload, recluster: true, infer: false });
      return result.state !== 'failed';
    }
    return { sync, refresh, invalidate, recluster, result: () => result };
  }

  function create({ make, action, t, repaint, notice, api, active, configure, refreshTasks }) {
    const read = key => { try { return root.localStorage.getItem(key); } catch (_) { return null; } };
    let folders = [], revision = null, loading = null, saving = false, failed = false;
    let lastRead = 0;
    let selection = read(PICK) || '';
    let cache = null;
    let dragging = null;
    let navTop = 0, navLeft = 0;
    const ai = api && topicSync({ api, active, repaint });
    root.document.addEventListener('visibilitychange', () => {
      if (active()) { refresh(); repaint(); }
    });
    let topics = [], topicByTask = new Map();
    const deleted = new Set();
    const personal = () => folders.find(f => f.id === selection);
    const selected = () => personal() || topics.find(f => f.id === selection);
    const directory = () => selection.startsWith('dir:') ? selection.slice(4) : '';
    const owner = id => folders.find(f => f.ids.includes(id));

    function select(id) {
      if (id !== selection) cache = null;
      selection = id;
      try { root.localStorage.setItem(PICK, id); } catch (_) { /* session only */ }
      repaint();
    }
    function accept(data) {
      if (!Number.isSafeInteger(data.revision) || !Array.isArray(data.folders)) throw new Error('Invalid groups');
      if (revision !== null && data.revision <= revision) return false;
      revision = data.revision;
      folders = data.folders;
      cache = null;
      return true;
    }

    async function load() {
      const wasFailed = failed;
      try {
        let data = await api(endpoint);
        const raw = revision === null ? read(KEY) : null;
        const legacy = raw && readFolders(raw);
        if (legacy?.length) {
          data = await api(endpoint, { revision: data.revision, import: true, folders: legacy });
        }
        const changed = accept(data);
        if (legacy?.length) {
          try { if (read(KEY) === raw) root.localStorage.removeItem(KEY); } catch (_) { /* keep the original */ }
        }
        failed = false;
        if (changed || wasFailed) repaint();
      } catch (_) {
        failed = true;
        if (!wasFailed) repaint();
      }
    }
    function refresh() {
      if (loading || saving) return loading;
      lastRead = Date.now();
      loading = load().finally(() => { loading = null; });
      return loading;
    }
    root.setInterval(() => { if (active()) refresh(); }, 15000);

    async function save(next, id = selection, expected = revision) {
      if (expected !== revision) { notice(t('airGroupConflict')); return false; }
      if (revision === null || saving) { notice(t('airGroupSaveFailed')); return false; }
      saving = true;
      const previous = selection;
      try {
        const data = await api(endpoint, { revision, folders: next });
        accept(data);
        failed = false;
        select(previous === selection ? id : selection);
        return true;
      } catch (err) {
        if (err.code === 'group_conflict') await load();
        notice(t(err.code === 'group_conflict' ? 'airGroupConflict' : 'airGroupSaveFailed'));
        return false;
      } finally {
        saving = false;
      }
    }

    function members(data, api, redraw) {
      const folder = selected();
      if (!folder) return null;
      const pool = new Map(data.tasks.map(task => [task.id, task]));
      const key = JSON.stringify([folder.id, folder.ids]);
      const cursor = data.cursor ?? data;
      if (cache?.key !== key || cache.cursor !== cursor) {
        const missing = folder.ids.filter(id => !pool.has(id));
        // Retain the previous page while a live update refreshes older tasks.
        const rows = cache?.key === key ? cache.rows : new Map();
        const request = { key, cursor, rows, loading: !!missing.length };
        cache = request;
        if (missing.length) {
          fetchMembers(missing, api, () => cache === request)
            .then(tasks => {
              if (cache !== request) return;
              for (const id of missing) rows.delete(id);
              for (const task of tasks) rows.set(task.id, task);
            })
            .catch(() => { request.failed = true; })
            .finally(() => {
              request.loading = false;
              if (cache === request) redraw();
            });
        }
      }
      // Paging elsewhere may evict a live row without changing the cursor.
      for (const id of folder.ids) if (pool.has(id)) cache.rows.set(id, pool.get(id));
      return { loading: cache.loading, failed: cache.failed, tasks: folder.ids.map(id => cache.rows.get(id)).filter(Boolean) };
    }

    async function deleteGroup(group, expected, dialog) {
      if (saving || expected === null) return;
      if (expected !== revision) { notice(t('airGroupChanged')); dialog?.close(); return; }
      const scope = { name: group.name, n: group.ids.length };
      if (!root.confirm(t('airGroupConfirm', scope)) || !root.confirm(t('airGroupFinalConfirm', scope))) return;
      dialog?.close();
      saving = true;
      repaint();
      let message;
      try {
        const result = await api(endpoint + '/delete', {
          groupId: group.id, revision: expected, taskIds: group.ids, confirmed: true,
        });
        accept(result);
        for (const id of result.deleted) deleted.add(id);
        cache = null;
        if (result.skipped.length) {
          const reasons = {
            task_busy: 'airErrTaskBusy', task_workspace_dirty: 'airErrWorkspaceDirty',
            task_workspace_unmerged: 'airErrWorkspaceUnmerged', task_session_shared: 'airErrSessionShared',
            shell_workspace_referenced: 'airErrShellWorkspaceReferenced', task_group_lineage: 'airGroupLineage',
            task_workspace_unverifiable: 'airErrWorkspaceUnverifiable', TASK_HISTORY_REFERENCED: 'airDeleteRiskReferenced',
          };
          message = t('airGroupSkipped', { n: result.deleted.length, left: result.skipped.length,
            reason: t(reasons[result.skipped[0].reason] || 'airGroupProtected') });
        } else {
          if (selection === group.id) select('');
          message = t('airGroupDeleted', scope);
        }
      } catch (err) {
        message = t(err.code === 'group_conflict' ? 'airGroupChanged' : 'airGroupDeleteFailed');
        await load();
      } finally {
        saving = false;
        ai?.invalidate();
        repaint();
        notice(message);
        void refreshTasks?.();
      }
    }

    // Keep the dialog outside the console subtree so live repaints cannot
    // interrupt an edit or IME composition.
    function edit({ folder, task } = {}) {
      // A poll may update folders while the user is editing a previous version.
      const openedAt = revision;
      const dialog = make('dialog', null, 'task-folder-dialog');
      const commit = async (next, id) => {
        if (await save(next, id, openedAt) || openedAt !== revision) dialog.close();
        else error.textContent = t('airGroupSaveFailed');
      };
      const form = make('form');
      const heading = make('h3', t(task ? 'airGroupMove' : folder ? 'airGroupEdit' : 'airGroupNew'));
      heading.id = 'task-folder-dialog-title';
      dialog.setAttribute('aria-labelledby', heading.id);
      form.append(heading);
      const input = make('input');
      input.placeholder = t('airGroupName');
      input.setAttribute('aria-label', input.placeholder);
      input.autocomplete = 'off';
      input.maxLength = 60;
      input.value = folder?.name || '';
      const pick = make('select');
      if (task) {
        form.append(make('p', task.title || t('airAdminUntitledTask')));
        pick.setAttribute('aria-label', t('airGroupMove'));
        const option = (id, label) => {
          const opt = make('option', label);
          opt.value = id;
          pick.append(opt);
        };
        const original = owner(task.id);
        if (original) option('', t('airGroupRemoveTask'));
        for (const f of folders) option(f.id, f.name);
        option('+', t('airGroupNew'));
        pick.value = original?.id || folders[0]?.id || '+';
        pick.onchange = () => { input.hidden = pick.value !== '+'; if (!input.hidden) input.focus(); };
        input.hidden = pick.value !== '+';
        form.append(pick);
      }
      const error = make('small', '', 'task-folder-error');
      error.setAttribute('role', 'alert');
      form.append(input, make('small', t('airGroupShared')), error);
      const actions = make('div');
      if (folder) actions.append(action(t('airGroupDelete'), () => deleteGroup(folder, openedAt, dialog), 'danger'));
      const submit = make('button', t('save'), 'primary');
      submit.type = 'submit';
      actions.append(action(t('cancel'), () => dialog.close()), submit);
      form.append(actions);
      form.onsubmit = async event => {
        event.preventDefault();
        const name = input.value.trim();
        let id = pick.value;
        let next = folders;
        if (!input.hidden) {
          if (!name || folders.some(f => f.id !== folder?.id && f.name.toLowerCase() === name.toLowerCase())) {
            error.textContent = t('airGroupInvalid');
            input.focus();
            return;
          }
          // LAN HTTP pages may lack randomUUID (secure contexts only).
          id = folder?.id || 'folder:' + root.crypto.getRandomValues(new Uint32Array(3)).join('-');
          next = folder ? folders.map(f => f.id === id ? { ...f, name } : f) : [...folders, { id, name, ids: [] }];
        }
        if (task) next = move(next, task.id, id);
        await commit(next, task || folder ? selection : id);
      };
      dialog.append(form);
      dialog.onclose = () => dialog.remove();
      root.document.body.append(dialog);
      dialog.showModal();
      (input.hidden ? pick : input).focus();
    }

    function render(nav, dirs, data) {
      if (active() && Date.now() - lastRead >= 15000) refresh();
      const stats = data.taskStats;
      ai?.sync(data.cursor ?? data);
      const result = ai?.result();
      if (result) {
        topics = topicFolders(result, folders, t('airTopicUnassigned'), data.tasks, deleted);
        topicByTask = new Map();
        for (const topic of topics) for (const id of topic.ids) topicByTask.set(id, topic);
      }
      const restoring = (revision === null && selection.startsWith('folder:')) || selection.startsWith('topic:') && result?.state === 'loading';
      if (!restoring && !selected() && !dirs.some(d => d.id === directory())) selection = '';
      const focus = nav.contains(root.document.activeElement);
      nav.onscroll = () => { navTop = nav.scrollTop; navLeft = nav.scrollLeft; };
      const choice = (id, label, count) => {
        const button = action('', () => select(id), 'task-folder-choice');
        button.setAttribute('aria-pressed', String(id === selection));
        button.title = label;
        button.append(make('span', label));
        if (count != null) button.append(make('small', String(count)));
        return button;
      };
      nav.replaceChildren(choice('', t('airAdminAllTasks'), stats?.all?.total));
      function openPromptDialog(currentResult) {
        const presets = Array.isArray(currentResult.presets) && currentResult.presets.length
          ? currentResult.presets
          : [
            { id: 'goal', name: t('airTopicPresetGoal'), prompt: '' },
            { id: 'stage', name: t('airTopicPresetStage'), prompt: '' },
            { id: 'priority', name: t('airTopicPresetPriority'), prompt: '' },
            { id: 'architecture', name: t('airTopicPresetArchitecture'), prompt: '' },
            { id: 'custom', name: t('airTopicPresetCustom'), prompt: '' },
          ];
        const labelFor = preset => {
          const map = {
            goal: 'airTopicPresetGoal',
            stage: 'airTopicPresetStage',
            priority: 'airTopicPresetPriority',
            architecture: 'airTopicPresetArchitecture',
            custom: 'airTopicPresetCustom',
          };
          return map[preset.id] ? t(map[preset.id]) : (preset.name || preset.id);
        };
        const promptFor = id => (presets.find(p => p.id === id)?.prompt || '');
        const cfg = currentResult.config || {};
        let selectedPreset = presets.some(p => p.id === cfg.presetId) ? cfg.presetId : presets[0].id;
        const dialog = make('dialog', null, 'task-folder-dialog task-topic-dialog');
        const form = make('form');
        const title = make('h3', t('airTopicPromptTitle'));
        title.id = 'task-topic-dialog-title';
        dialog.setAttribute('aria-labelledby', title.id);
        form.append(title, make('p', t('airTopicPromptHint')));
        const presetRow = make('div', null, 'task-topic-presets');
        const textarea = make('textarea', null, 'task-topic-textarea');
        textarea.rows = 5;
        textarea.maxLength = 1200;
        textarea.placeholder = t('airTopicPromptPlaceholder');
        textarea.setAttribute('aria-label', t('airTopicPromptLabel'));
        textarea.value = cfg.customPrompt || promptFor(selectedPreset);
        const presetButtons = [];
        function paintPresets() {
          for (const btn of presetButtons) {
            btn.setAttribute('aria-pressed', String(btn.dataset.preset === selectedPreset));
          }
        }
        for (const preset of presets) {
          const btn = action(labelFor(preset), () => {
            selectedPreset = preset.id;
            textarea.value = promptFor(preset.id);
            paintPresets();
            if (preset.id === 'custom') textarea.focus();
          }, 'task-topic-preset');
          btn.dataset.preset = preset.id;
          presetButtons.push(btn);
          presetRow.append(btn);
        }
        paintPresets();
        const error = make('small', '', 'task-folder-error');
        error.setAttribute('role', 'alert');
        form.append(make('small', t('airTopicPromptTemplates')), presetRow, textarea, error);
        const actions = make('div');
        const submit = make('button', t('airTopicPromptSave'), 'primary');
        submit.type = 'submit';
        actions.append(action(t('cancel'), () => dialog.close()), submit);
        form.append(actions);
        form.onsubmit = async event => {
          event.preventDefault();
          const textValue = textarea.value.trim();
          const templatePrompt = promptFor(selectedPreset).trim();
          const usePreset = selectedPreset !== 'custom' && textValue === templatePrompt;
          submit.disabled = true;
          const ok = await ai.recluster({
            presetId: usePreset ? selectedPreset : 'custom',
            customPrompt: usePreset ? '' : textValue,
          });
          submit.disabled = false;
          if (ok) dialog.close();
          else error.textContent = t('airTopicPromptSaveFailed');
        };
        dialog.append(form);
        dialog.onclose = () => dialog.remove();
        root.document.body.append(dialog);
        dialog.showModal();
      }
      if (result) {
        const header = make('div', null, 'task-topic-header');
        const head = make('strong', t('airTopicHeading'), 'task-topic-heading');
        head.title = t('airTopicHint');
        const tools = make('div', null, 'task-topic-tools');
        const promptBtn = action(t('airTopicPromptBtn'), () => openPromptDialog(result), 'task-topic-tool');
        promptBtn.title = t('airTopicPromptTitle');
        const reclusterBtn = action('↻', () => void ai.recluster(), 'task-topic-tool task-topic-recluster');
        reclusterBtn.title = t('airTopicRecluster');
        reclusterBtn.setAttribute('aria-label', t('airTopicRecluster'));
        reclusterBtn.disabled = result.state === 'loading' || result.state === 'disabled';
        tools.append(promptBtn, reclusterBtn);
        header.append(head, tools);
        nav.append(header);
        if (result.state === 'loading' || result.state === 'pending') {
          const status = make('small', result.state === 'loading' ? t('loading')
            : t('airTopicProgress', { n: result.remaining }), 'task-topic-status');
          status.setAttribute('role', 'status');
          nav.append(status);
        } else if (result.state === 'disabled') {
          nav.append(action(t('airTopicConfigure'), () => { ai.invalidate(); configure(); }, 'task-topic-action'));
        } else if (result.state === 'failed') {
          nav.append(action(t('airTopicRetry'), ai.refresh, 'task-topic-action'));
        }
        for (const topic of topics) {
          const button = choice(topic.id, topic.name, topic.ids.length);
          button.classList.add('task-topic');
          if (topic.id === 'topic:') { nav.append(button); continue; }
          const line = make('div', null, 'task-folder-line');
          const remove = action(t('delete'), () => deleteGroup(topic, revision), 'task-folder-manage danger');
          remove.title = t('airGroupDeleteLabel', { name: topic.name });
          remove.setAttribute('aria-label', remove.title);
          remove.disabled = saving || revision === null || failed;
          line.append(button, remove);
          nav.append(line);
        }
        nav.append(make('strong', t('airTopicPersonal')));
      }
      if (failed) nav.append(action(t('airGroupLoadFailed'), refresh, 'task-topic-action'));
      if (revision === null && !failed) nav.append(make('small', t('loading')));
      if (saving) nav.append(make('small', t('loading'), 'task-topic-status'));
      else if (revision !== null) nav.append(action('＋ ' + t('airGroupNew'), () => edit(), 'task-folder-add'));
      for (const folder of folders) {
        const line = make('div', null, 'task-folder-line');
        const manage = action('···', () => edit({ folder }), 'task-folder-manage');
        manage.disabled = saving;
        manage.title = t('airGroupManage', { name: folder.name });
        manage.setAttribute('aria-label', manage.title);
        const target = choice(folder.id, folder.name, folder.ids.length);
        target.ondragover = event => {
          if (!dragging) return;
          event.preventDefault();
          event.dataTransfer.dropEffect = 'move';
          target.classList.add('is-drop-target');
        };
        target.ondragleave = () => target.classList.remove('is-drop-target');
        target.ondrop = event => {
          if (!dragging) return;
          event.preventDefault();
          target.classList.remove('is-drop-target');
          const taskId = dragging;
          dragging = null;
          save(move(folders, taskId, folder.id));
        };
        line.append(target, manage);
        nav.append(line);
      }
      if (dirs.length) nav.append(make('strong', t('airGroupByDir')));
      for (const dir of dirs) {
        const button = choice('dir:' + dir.id, dir.name || dir.id, stats ? stats[dir.id]?.total || 0 : null);
        if (dir.path) button.title += ' · ' + dir.path;
        nav.append(button);
      }
      nav.scrollTop = navTop;
      nav.scrollLeft = navLeft;
      const selectedButton = nav.querySelector('[aria-pressed="true"]');
      if (focus) selectedButton?.focus({ preventScroll: true });
      if (selectedButton && nav.dataset.selection !== selection) {
        nav.dataset.selection = selection;
        const box = selectedButton.getBoundingClientRect(), bounds = nav.getBoundingClientRect();
        if (box.left < bounds.left || box.right > bounds.right) nav.scrollLeft += box.left - bounds.left - 8;
        if (box.top < bounds.top || box.bottom > bounds.bottom) nav.scrollTop += box.top - bounds.top - 8;
      }
    }

    function decorate(row, task) {
      const folder = owner(task.id) || topicByTask.get(task.id);
      row.draggable = true;
      row.ondragstart = event => {
        dragging = task.id;
        event.dataTransfer.effectAllowed = 'move';
        event.dataTransfer.setData('application/x-multicc-task', task.id);
      };
      row.ondragend = () => { dragging = null; };
      const button = action(t('airGroupShort'), event => {
        event.stopPropagation();
        edit({ task });
      }, 'task-folder-move');
      button.disabled = revision === null;
      button.onkeydown = event => event.stopPropagation();
      button.title = t('airGroupMoveTask', { name: task.title || t('airAdminUntitledTask') });
      button.setAttribute('aria-label', button.title);
      row.append(button);
      if (folder && !selected()) row.querySelector('.task-meta').prepend(make('span', folder.name, 'task-folder-tag'));
    }

    return { refresh, render, members, decorate, directory, selected, personal,
      retry: () => { cache = null; repaint(); },
      remove: taskId => { if (owner(taskId)) return save(move(folders, taskId, '')); },
      add: (taskId, id) => { if (folders.some(f => f.id === id)) return save(move(folders, taskId, id)); },
    };
  }

  if (typeof module !== 'undefined') module.exports = { readFolders, move, fetchMembers, topicSync, topicFolders };
  if (root) root.MultiCCAirTaskGroups = { create };
})(typeof window === 'undefined' ? null : window);
