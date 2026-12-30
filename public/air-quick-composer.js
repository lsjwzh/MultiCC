'use strict';

(function installAirQuickComposer(root) {
  const PILL_TEXT_CLASS = 'mc-composer__pill-text';

  function pillTextHost(pill) {
    let host = null;
    for (const child of pill.children) if (child.classList.contains(PILL_TEXT_CLASS)) host = child;
    if (!host) {
      host = pill.ownerDocument.createElement('span');
      host.className = PILL_TEXT_CLASS;
      pill.replaceChildren(host);
    }
    if (!host.firstElementChild) {
      const run = pill.ownerDocument.createElement('span');
      run.className = PILL_TEXT_CLASS + '-run';
      host.append(run);
    }
    return [host, host.firstElementChild];
  }

  function measurePillText(host) {
    try {
      const range = host.ownerDocument.createRange();
      range.selectNodeContents(host);
      return range.getBoundingClientRect().width;
    } catch (_) { return 0; }
  }

  function setPillText(pill, text) {
    if (!pill) return;
    const [host, run] = pillTextHost(pill);
    if (run.textContent !== text) run.textContent = text;
    const width = host.clientWidth;
    const reduceMotion = pill.ownerDocument.defaultView?.matchMedia?.('(prefers-reduced-motion: reduce)')?.matches;
    const overflow = width && !pill.hidden ? Math.ceil(measurePillText(host)) - width : 0;
    const shift = overflow >= 2 && !reduceMotion ? `-${overflow}px` : '';
    const duration = shift ? `${Math.min(20, Math.max(2.4, overflow / 18 + 1.2)).toFixed(1)}s` : '';
    for (const [name, value] of [['--mc-pill-marquee-shift', shift], ['--mc-pill-marquee-duration', duration]]) {
      if ((pill.style.getPropertyValue(name) || '') === value) continue;
      if (value) pill.style.setProperty(name, value); else pill.style.removeProperty(name);
    }
    const marquee = !!shift;
    if (marquee !== pill.classList.contains('is-marquee')) pill.classList.toggle('is-marquee', marquee);
  }

  function create(deps) {
    const {
      window, document, location, sessionStorage, crypto, $, node, t, api, notice, refresh,
      navigate, render, renderComposerControls, providerDisplayName, laneRouteLabel,
      cliOffersInChat, firstChatCli, tierNudge, getData, getDirectoryId,
    } = deps;

    let quickCreateAttempt = null;
    let retentionPreview = null;
    let quickRuntime = {};
    let quickRuntimeDirty = false;
    let quickRoles = [];

    function quickTaskId() {
      return crypto.randomUUID ? crypto.randomUUID() : `air-${Date.now()}-${Math.random().toString(16).slice(2)}`;
    }

    function uploadQuickTaskFiles(files) {
      const helper = window.MultiCCAttachmentPreview;
      if (!helper || typeof helper.uploadQuickTaskFiles !== 'function') return Promise.resolve();
      return helper.uploadQuickTaskFiles(files, {
        document, container: $('quick-task-files'), attachButton: $('quick-task-attach'),
        fileInput: $('quick-task-file-input'), fetch: window.fetch.bind(window), t,
        isAttachEnabled: () => !!getDirectoryId(),
        uploadUrl: () => {
          const remote = window.MultiCCAirQuickMachine?.selected?.();
          return remote ? `/api/machines/${encodeURIComponent(remote.id)}/proxy/api/upload` : '/api/upload';
        },
      });
    }

    function quickStatus(text, capacity = false) {
      $('quick-task-status').textContent = text || '';
      $('quick-task-status').classList.toggle('capacity-error', capacity);
    }

    function quickTargetDirectoryId() {
      return window.MultiCCAirQuickMachine ? window.MultiCCAirQuickMachine.targetDirectoryId() : getDirectoryId();
    }

    const retentionDialog = $('task-retention-dialog');
    const closeRetention = () => retentionDialog.close();
    $('task-retention-close').onclick = closeRetention;
    $('task-retention-cancel').onclick = closeRetention;
    $('quick-task-retention').onclick = async () => {
      const dirId = quickTargetDirectoryId();
      if (!dirId) return;
      retentionPreview = null;
      $('task-retention-delete').disabled = true;
      $('task-retention-list').replaceChildren();
      $('task-retention-summary').textContent = t('airAdminLoading');
      retentionDialog.showModal();
      try {
        const preview = await api(`/api/task-board/directories/${encodeURIComponent(dirId)}/retention`);
        if (!retentionDialog.open || dirId !== quickTargetDirectoryId()) return;
        retentionPreview = { dirId, tasks: preview.tasks || [] };
        $('task-retention-summary').textContent = retentionPreview.tasks.length
          ? t('airRetentionSummary', { count: preview.count, limit: preview.limit, n: retentionPreview.tasks.length })
          : t('airRetentionEmpty');
        $('task-retention-list').replaceChildren(...retentionPreview.tasks.map(task => node('div',
          `${task.title || task.id} · ${new Date(task.lastInteractionAt).toLocaleString()}`)));
        $('task-retention-delete').disabled = !retentionPreview.tasks.length;
      } catch (error) { $('task-retention-summary').textContent = error.message; }
    };
    $('task-retention-delete').onclick = async () => {
      const preview = retentionPreview;
      if (!preview?.tasks?.length) return;
      $('task-retention-delete').disabled = true;
      try {
        const result = await api(`/api/task-board/directories/${encodeURIComponent(preview.dirId)}/retention`,
          { taskIds: preview.tasks.map(task => task.id) });
        closeRetention();
        await refresh();
        quickStatus(t('airRetentionDone', { deleted: result.deleted.length, skipped: result.skipped.length }));
      } catch (error) {
        $('task-retention-summary').textContent = error.message;
        $('task-retention-delete').disabled = false;
      }
    };

    function openNewTaskComposer() {
      const dialog = $('quick-task-dialog');
      if (!getData() || !getDirectoryId() || dialog.open) return;
      window.MultiCCAirQuickMachine?.syncDialog?.();
      const picker = $('quick-task-dialog-directory');
      picker.disabled = false;
      const admin = window.MultiCCAirAdmin;
      if (admin?.consoleView?.() === 'groups' && !$('console-center').hidden && !window.MultiCCAirQuickMachine?.selected?.()) {
        const dir = admin.consoleDirectory();
        if (dir && Array.from(picker.options).some(option => option.value === dir)) {
          picker.value = dir;
          picker.dispatchEvent(new Event('change'));
        }
      }
      $('quick-task-slot').append($('quick-task-form'));
      dialog.showModal();
      window.__airQuickFold?.unfold?.();
      $('quick-task-input').focus();
    }

    function closeNewTaskComposer() {
      const dialog = $('quick-task-dialog');
      if (dialog.open) dialog.close();
    }

    $('quick-task-dialog').addEventListener('close', () => {
      $('empty').append($('quick-task-form'));
      window.MultiCCAirQuickMachine?.resetDialog?.();
      $('quick-task-dialog-directory').disabled = false;
      window.__airQuickFold?.fold?.();
    });
    $('quick-task-dialog-close').onclick = closeNewTaskComposer;

    function quickClis() {
      const m = window.MultiCCAirQuickMachine;
      const data = getData();
      return m?.selected?.() ? (m.clis() || []) : (Array.isArray(data?.clis) ? data.clis : []);
    }

    function quickCli() {
      const clis = quickClis();
      if (quickRuntime.cli && (!clis.length || clis.includes(quickRuntime.cli))) return quickRuntime.cli;
      return clis.find(cliOffersInChat) || clis[0] || firstChatCli();
    }

    function renderQuickPills() {
      const ai = $('quick-ai-pill'), role = $('quick-role-pill');
      if (!ai || !role) return;
      const directoryId = getDirectoryId();
      const cli = quickCli();
      const remoteMachine = window.MultiCCAirQuickMachine?.selected?.() || null;
      const nativeRoute = window.MultiCCProviderCatalog.nativeRouteLabel(cli);
      const agyAccount = cli === 'agy'
        ? (quickRuntime.agyAccountName || (!remoteMachine ? window.runConfigAgyAccountLabel?.(quickRuntime.cliAccounts?.agy, render) : '') || '')
        : '';
      const route = agyAccount || nativeRoute || providerDisplayName(quickRuntime.providerName || quickRuntime.provider || '') || t('airQuickDefaultRoute');
      const model = window.runConfigModelLabel(cli, quickRuntime.model, quickRuntime.effort, quickRuntime.cliAccounts?.agy, t('airQuickDefaultModel'), render);
      const pillApi = window.MultiCCRunConfig;
      const pillView = pillApi ? pillApi.pillModel({
        current: { ...quickRuntime, cli },
        next: { ...quickRuntime, cli, model },
        pending: false,
        currentRoute: route,
        currentModel: model,
        skipLocalAgyCache: !!remoteMachine,
      }) : null;
      setPillText(ai, pillView ? pillApi.pillText(pillView) : [laneRouteLabel(cli, route), model].join(' · '));
      if (pillView) {
        ai.dataset.mark = pillView.mark || '';
        ai.classList.toggle('is-auto', pillView.tone === 'auto');
        ai.classList.toggle('is-pending', !!pillView.pending);
      }
      ai.title = t('airQuickAiTitle');
      role.textContent = quickRoles.length ? t('airQuickRoleCount', { n: quickRoles.length }) : t('airQuickAddRole');
      role.title = t('airQuickRoleTitle');
      tierNudge?.renderQuick(quickRuntime.providerSelection, !directoryId);
      for (const pill of [ai, role]) pill.disabled = !directoryId;
    }

    async function refreshRunConfigPresetNames() {
      if (await window.MultiCCRunConfig?.refreshPresetCatalog(api)) {
        renderQuickPills();
        renderComposerControls();
      }
    }

    function openQuickConfiguration() {
      const directoryId = getDirectoryId();
      if (!directoryId || !window.MultiCCRunConfig) return;
      const machine = window.MultiCCAirQuickMachine;
      const remote = machine?.selected?.() || null;
      window.MultiCCRunConfig.open({ task: { title: t('airNewTask') }, configuration: { ...quickRuntime, cli: quickCli() } },
        remote ? machine.clis() : getData()?.clis, runtime => { quickRuntime = runtime; quickRuntimeDirty = true; renderQuickPills(); },
        { preferLastSmartRules: true, ...(remote ? { request: machine.request } : {}) });
    }

    function openQuickRoles() {
      if (!getDirectoryId()) return;
      window.MultiCCAirRoles.open({
        roleBindings: { version: 0, bindings: quickRoles }, api,
        save: async bindings => { quickRoles = bindings; renderQuickPills(); },
      });
    }

    async function submitQuickTask(event) {
      event.preventDefault();
      const data = getData();
      const targetDirectoryId = quickTargetDirectoryId();
      if (!data || !targetDirectoryId) return;
      const typed = $('quick-task-input').value.trim();
      if (!typed) return;
      const paths = [...$('quick-task-files').querySelectorAll('[data-path]')].map(chip => chip.dataset.path);
      const text = typed + (paths.length ? t('airQuickAttachments', { paths: paths.join(' ') }) : '');
      const runtime = { cli: quickCli() };
      for (const key of ['provider', 'providerSelection', 'model', 'effort', 'claudeWorkflow', 'preferSubtasks']) {
        // 未动过胶囊时只带真值（员工默认照常填充）；用户在 run-config 里明确
        // 保存过（dirty）时连 null 一起带上——null 是「用该 CLI 默认」的显式
        // 意图，必须能覆盖指派员工的存档默认（如被切走的旧 CLI 模型）。
        if (quickRuntime[key] !== undefined && (quickRuntime[key] || quickRuntimeDirty)) {
          runtime[key] = quickRuntime[key] ?? null;
        }
      }
      tierNudge?.collectQuick(runtime);
      if (quickRuntimeDirty && quickRuntime.subagentInherited) {
        // 明确选「跟随主线路」同样是显式意图：发 null 覆盖员工存档的
        // subagent，不能让后端在同 CLI 指派时继承存档值。
        runtime.subagent = null;
      } else if (!quickRuntime.subagentInherited && !quickRuntime.subagent?.inherited && (quickRuntime.subagent || quickRuntimeDirty)) runtime.subagent = quickRuntime.subagent || null;
      const unattended = $('quick-task-unattended').checked ? window.MultiCCAirUnattended?.collect?.(text) || null : null;
      const assigneeEmployeeId = window.MultiCCAirEmployeePicker?.selectedId?.() || null;
      const fingerprint = JSON.stringify([targetDirectoryId, text, runtime, quickRoles, unattended, assigneeEmployeeId]);
      if (!quickCreateAttempt || quickCreateAttempt.fingerprint !== fingerprint) {
        quickCreateAttempt = { fingerprint, createId: quickTaskId(), sendId: quickTaskId() };
      }
      const attempt = quickCreateAttempt;
      let created = null;
      const quickMachine = window.MultiCCAirQuickMachine?.selected?.() || null;
      const targetApi = window.MultiCCAirQuickMachine?.request || api;
      const groupId = !quickMachine && window.MultiCCAirAdmin?.activeGroup?.();
      $('quick-task-submit').disabled = true;
      if ($('quick-task-dialog').open) $('quick-task-dialog-directory').disabled = true;
      quickStatus(t('airQuickCreating'));
      try {
        const title = typed.split(/\n/).find(Boolean).trim().slice(0, 120);
        created = await targetApi('/api/air/tasks', { dirId: targetDirectoryId, title, clientMsgId: attempt.createId, ...runtime, ...(assigneeEmployeeId ? { assigneeEmployeeId } : {}) });
        if (groupId) window.MultiCCAirAdmin.addToGroup(created.taskId, groupId);
        quickStatus(t('airQuickWritingFirstMessage'));
        if (quickRoles.length) {
          await targetApi(`/api/air/tasks/${encodeURIComponent(created.taskId)}/roles`, {
            bindings: quickRoles, expectedVersion: 0, clientMsgId: `${attempt.createId}-roles`,
          });
        }
        if (quickRuntime.cliAccounts && Object.keys(quickRuntime.cliAccounts).length) {
          await targetApi(`/api/sessions/${encodeURIComponent(created.sessionId)}`, { cliAccounts: quickRuntime.cliAccounts }, 'PATCH');
        }
        await targetApi(`/api/task-shell-tasks/${encodeURIComponent(created.taskId)}/messages`, {
          text, clientMsgId: attempt.sendId, intent: 'work', ...(unattended ? { unattended } : {}),
        });
        quickCreateAttempt = null;
        $('quick-task-input').value = '';
        window.MultiCCAirUnattended?.reset?.();
        window.MultiCCAirEmployeePicker?.reset?.();
        quickRoles = [];
        tierNudge?.resetQuick();
        // quickRuntimeDirty 保持不变：在 run-config 里明确保存过的选择
        //（含显式 null）对同一 composer 的后续任务继续生效；切机器时才重置。
        renderQuickPills();
        window.MultiCCAttachmentPreview?.clearContainer ? window.MultiCCAttachmentPreview.clearContainer($('quick-task-files')) : $('quick-task-files').replaceChildren();
        $('quick-task-form').dispatchEvent(new CustomEvent('air:quick-task-created'));
        closeNewTaskComposer();
        if (quickMachine) { location.href = window.MultiCCAirQuickMachine.taskUrl(targetDirectoryId, created.taskId); return; }
        await refresh();
        navigate(targetDirectoryId, created.taskId);
      } catch (error) {
        if (created?.taskId) {
          if (quickMachine) { location.href = window.MultiCCAirQuickMachine.taskUrl(targetDirectoryId, created.taskId); return; }
          sessionStorage.setItem(`air:draft:${created.taskId}`, text);
          quickCreateAttempt = null;
          closeNewTaskComposer();
          await refresh();
          navigate(targetDirectoryId, created.taskId);
          notice(t('airQuickFirstMessageUnconfirmed', { msg: error.message }));
        } else {
          const full = error.code === 'task_shell_task_limit';
          quickStatus(full ? t('airRetentionFull', { count: error.count ?? 4096, limit: error.limit ?? 4096 }) : error.message, full);
        }
      } finally {
        $('quick-task-submit').disabled = false;
        $('quick-task-dialog-directory').disabled = false;
      }
    }

    function syncLastRuntime(lastRuntime) {
      if (lastRuntime && !quickRuntimeDirty) {
        quickRuntime = { ...lastRuntime };
        renderQuickPills();
      }
    }

    function resetRouteOnMachineChanged() {
      for (const k of ['cli', 'provider', 'providerName', 'providerSelection', 'agyAccountName', 'model', 'effort', 'cliAccounts']) delete quickRuntime[k];
      quickRuntimeDirty = false;
      tierNudge?.resetQuick();
      renderQuickPills();
    }

    return {
      closeNewTaskComposer,
      openNewTaskComposer,
      openQuickConfiguration,
      openQuickRoles,
      quickCli,
      quickStatus,
      refreshRunConfigPresetNames,
      renderQuickPills,
      resetRouteOnMachineChanged,
      setPillText,
      submitQuickTask,
      syncLastRuntime,
      uploadQuickTaskFiles,
    };
  }

  root.MultiCCAirQuickComposer = { create, setPillText };
})(window);
