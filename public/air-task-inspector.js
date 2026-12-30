'use strict';

(function installAirTaskInspector(root) {
  function create(deps) {
    const {
      window, document, $, node, t, label, api, notice, refresh, refreshEntry,
      navigate, render, syncFrame, resourceText, taskStateSegments, renderStateSummary,
      stateClasses, getTaskId, getDirectoryId, getData, getEntry,
    } = deps;

    const blockerNames = {
      view_changed: t('airBlockViewChanged'),
      final_run_result_required: t('airBlockFinalRunResult'),
      run_not_succeeded: t('airBlockRunNotSucceeded'),
      code_observation_required: t('airBlockCodeObservation'),
      integration_receipt_required: t('airBlockIntegrationReceipt'),
      baseline_revalidation_required: t('airBlockBaselineRevalidation'),
      source_writer_barrier_required: t('airBlockSourceWriterBarrier'),
      separation_application_required: t('airBlockSeparationApplication'),
      fork_source_dirty: t('airBlockForkSourceDirty'),
      fork_source_busy: t('airBlockForkSourceBusy'),
      workspace_busy: t('airBlockWorkspaceBusy'),
      separation_barrier_unavailable: t('airBlockBarrierUnavailable'),
      delivery_evidence_unavailable: t('airBlockDeliveryEvidenceUnavailable'),
      separation_application_unavailable: t('airBlockApplicationUnavailable'),
    };
    const DELIVERY_STEP_FALLBACKS = [
      t('airStepTurnSucceeded'), t('airStepCodeDelivered'), t('airStepSourceStable'), t('airStepAttribution'),
    ];
    const TASK_ACTION_ERRORS = {
      task_busy: t('airErrTaskBusy'),
      task_archived: t('airErrTaskArchived'),
      task_deleting: t('airErrTaskDeleting'),
      title_required: t('airErrTitleRequired'),
      title_too_long: t('airErrTitleTooLong'),
      task_workspace_dirty: t('airErrWorkspaceDirty'),
      task_workspace_unmerged: t('airErrWorkspaceUnmerged'),
      task_workspace_backup_failed: t('airErrWorkspaceBackupFailed'),
      task_workspace_unverifiable: t('airErrWorkspaceUnverifiable'),
      task_session_shared: t('airErrSessionShared'),
      shell_workspace_referenced: t('airErrShellWorkspaceReferenced'),
      task_shell_shared: t('airErrShellShared'),
      carry_apply_failed: t('airErrCarryApplyFailed'),
      WORKTREE_MIGRATION_SOURCE_DIRTY: t('airErrMoveDirty'),
      dirty: t('airErrMoveDirty'),
      active: t('airErrSessionActive'),
      unmerged: t('airErrUnmergedMove'),
    };

    function detailGroup(title, rows) {
      const section = node('section', null, 'detail-group');
      const heading = node('h3', title);
      const list = node('dl');
      for (const [key, value] of rows) list.append(node('dt', key), node('dd', value || '—'));
      section.append(heading, list);
      return section;
    }

    async function reconcileDelivery() {
      const taskId = getTaskId();
      if (!taskId) return;
      const buttons = [...document.querySelectorAll('[data-action="reconcile"]')];
      buttons.forEach(button => { button.disabled = true; });
      try {
        await api(`/api/air/tasks/${encodeURIComponent(taskId)}/delivery/reconcile`, {});
        await refreshEntry();
        notice(t('airReconcileDone'));
      } catch (error) { notice(error.message); }
      finally { buttons.forEach(button => { button.disabled = false; }); }
    }

    function actionButton(text, action, name) {
      const button = node('button', text);
      button.type = 'button';
      if (name) button.dataset.action = name;
      button.onclick = action;
      return button;
    }

    function taskActionError(error) {
      return TASK_ACTION_ERRORS[error?.code || ''] || TASK_ACTION_ERRORS[error?.message || '']
        || TASK_ACTION_ERRORS[(error?.reasons || [])[0] || ''] || error?.message || t('airErrActionFailed');
    }

    function taskDeleteRisks(error) {
      const reasons = new Set([error?.code, error?.message, ...(error?.reasons || [])]);
      return {
        referenced: reasons.has('TASK_HISTORY_REFERENCED'),
        dirty: reasons.has('task_workspace_dirty'),
        unmerged: reasons.has('task_workspace_unmerged'),
      };
    }

    function confirmRiskyTaskDelete(title, error) {
      const risks = taskDeleteRisks(error);
      if (!risks.referenced && !risks.dirty && !risks.unmerged) return false;
      const findings = [
        ...(risks.referenced ? [t('airDeleteRiskReferenced')] : []),
        ...(risks.dirty ? [t('airDeleteRiskDirty')] : []),
        ...(risks.unmerged ? [t('airDeleteRiskUnmerged')] : []),
      ];
      return window.confirm(t('airDeleteRiskConfirm', { title, findings: findings.join('\n') }));
    }

    async function taskAction(name, run) {
      const buttons = [...document.querySelectorAll(`[data-action="${name}"]`)];
      buttons.forEach(button => { button.disabled = true; });
      try { await run(); }
      catch (error) { notice(taskActionError(error)); }
      finally { buttons.forEach(button => { button.disabled = false; }); }
    }

    async function archiveTask(archive) {
      const taskId = getTaskId();
      if (!taskId) return;
      await taskAction(archive ? 'archive' : 'restore', async () => {
        await api(`/api/task-board/tasks/${encodeURIComponent(taskId)}/status`, { status: archive ? 'archived' : 'active' });
        await refresh();
        notice(archive ? t('airTaskArchived') : t('airTaskRestored'));
      });
    }

    async function deleteTaskById(task) {
      const taskId = getTaskId();
      const entry = getEntry();
      const selectedId = task?.id || taskId;
      if (!selectedId) return;
      const title = task?.title || (selectedId === taskId ? entry?.task?.title : '') || selectedId;
      if (!window.confirm(t('airDeleteTaskConfirm', { title }))) return;
      await taskAction('delete', async () => {
        const path = `/api/task-board/tasks/${encodeURIComponent(selectedId)}`;
        try {
          await api(path, undefined, 'DELETE');
        } catch (error) {
          const risks = taskDeleteRisks(error);
          if (!risks.referenced && !risks.dirty && !risks.unmerged) throw error;
          if (!confirmRiskyTaskDelete(title, error)) return;
          await api(path, { force: true }, 'DELETE');
        }
        window.MultiCCAirAdmin?.forgetTaskGroup?.(selectedId);
        if (selectedId === getTaskId()) navigate(getDirectoryId());
        await refresh();
        notice(t('airTaskDeleted'));
      });
    }

    async function deleteTask() {
      const taskId = getTaskId();
      const entry = getEntry();
      if (!taskId || !entry) return;
      await deleteTaskById({ id: taskId, dirId: getDirectoryId(), title: entry.task?.title });
    }

    function openMoveDialog() {
      const taskId = getTaskId();
      const data = getData();
      const entry = getEntry();
      const directoryId = getDirectoryId();
      if (!taskId || !data || !entry) return;
      const ownDirId = entry.task?.dirId
        || data.tasks?.find(task => task.id === taskId)?.dirId
        || directoryId;
      const targets = data.directories.filter(directory => directory.id !== ownDirId);
      if (!targets.length) { notice(t('airMoveNoTargets')); return; }
      const dialog = node('dialog', null, 'move-task-dialog');
      const form = node('form');
      form.method = 'dialog';
      form.append(node('span', t('airMoveToOtherDir'), 'eyebrow'), node('h2', t('airMoveTitle', { title: entry.task?.title || taskId })));
      form.append(node('p', t('airMoveHint')));
      const list = node('div', null, 'move-task-targets');
      let chosen = null;
      for (const directory of targets) {
        const option = node('label', null, 'move-task-target');
        const radio = node('input');
        radio.type = 'radio'; radio.name = 'move-task-target'; radio.value = directory.id;
        radio.onchange = () => { chosen = directory.id; confirm.disabled = false; };
        const copy = node('span');
        copy.append(node('strong', directory.name), node('small', directory.path));
        option.append(radio, copy);
        list.append(option);
      }
      form.append(list);
      const errorEl = node('p', '', 'move-task-error'); errorEl.setAttribute('role', 'alert');
      const footer = node('div', null, 'move-task-footer');
      const cancel = node('button', t('cancel')); cancel.type = 'submit';
      const confirm = node('button', t('airMoveConfirm'));
      confirm.type = 'button'; confirm.disabled = true; confirm.classList.add('primary');
      confirm.onclick = async () => {
        if (!chosen) return;
        confirm.disabled = true; errorEl.textContent = '';
        try {
          const result = await api(`/api/task-board/tasks/${encodeURIComponent(taskId)}/relocate`, { dirId: chosen });
          dialog.close();
          const directory = data.directories.find(item => item.id === chosen);
          const carried = result.carried ? (result.carried.files ? t('airMoveCarriedWithFiles', { n: result.carried.files }) : t('airMoveCarried')) : '';
          await refresh(); navigate(chosen, taskId);
          notice(t('airMoveDone', { dir: directory?.name || t('airMoveTargetFallback'), carried }));
        } catch (error) {
          const msg = taskActionError(error);
          errorEl.textContent = msg; notice(msg);
          confirm.disabled = false;
        }
      };
      footer.append(cancel, confirm);
      form.append(errorEl, footer);
      dialog.onclose = () => dialog.remove();
      dialog.append(form);
      document.body.append(dialog);
      dialog.showModal();
    }

    function openTaskTitleDialog() {
      const taskId = getTaskId();
      const data = getData();
      const entry = getEntry();
      const task = entry?.task?.id === taskId
        ? entry.task : data?.tasks?.find(candidate => candidate.id === taskId);
      if (!taskId || !task || document.querySelector('.rename-task-dialog')) return;
      const selectedTaskId = taskId;
      const currentTitle = String(task.title || '').trim();
      const dialog = node('dialog', null, 'rename-task-dialog');
      const form = node('form');
      form.append(node('span', t('airTitleDialogTitle'), 'eyebrow'), node('h2', t('airTitleDialogTitle')));
      form.append(node('p', t('airTitleDialogHint')));
      const labelEl = node('label', t('airTitleField'));
      const input = node('input');
      input.name = 'title'; input.type = 'text'; input.required = true; input.maxLength = 40;
      input.autocomplete = 'off'; input.value = currentTitle;
      labelEl.append(input);
      const error = node('p', '', 'rename-task-error');
      error.setAttribute('role', 'alert');
      const footer = node('div', null, 'rename-task-footer');
      const cancel = node('button', t('cancel'));
      cancel.type = 'button'; cancel.onclick = () => dialog.close();
      const save = node('button', t('save'));
      save.type = 'submit'; save.classList.add('primary');
      footer.append(cancel, save);
      form.append(labelEl, error, footer);
      form.onsubmit = async event => {
        event.preventDefault();
        const title = input.value.trim();
        if (!title) { error.textContent = t('airErrTitleRequired'); input.focus(); return; }
        if (title === currentTitle) { dialog.close(); return; }
        input.disabled = true; save.disabled = true; error.textContent = '';
        try {
          const result = await api(`/api/task-board/tasks/${encodeURIComponent(selectedTaskId)}/title`, { title });
          const updated = result.task || { id: selectedTaskId, title };
          const latestData = getData();
          const latestEntry = getEntry();
          if (latestData?.tasks) {
            const listed = latestData.tasks.find(item => item.id === selectedTaskId);
            if (listed) Object.assign(listed, updated);
          }
          if (latestEntry?.task?.id === selectedTaskId) Object.assign(latestEntry.task, updated);
          dialog.close();
          render();
          syncFrame();
          notice(t('airTitleUpdated'));
        } catch (cause) {
          error.textContent = taskActionError(cause) || t('airTitleUpdateFailed');
          input.disabled = false; save.disabled = false; input.focus();
        }
      };
      dialog.onclose = () => { $('task-title')?.focus(); dialog.remove(); };
      dialog.append(form);
      document.body.append(dialog);
      dialog.showModal();
      input.focus(); input.select();
    }

    async function decideSeparation(value, separation, decision) {
      await taskAction(`separation-${decision}`, async () => {
        let result;
        try {
          result = await api(`/api/sessions/${encodeURIComponent(value.sessionId)}/task-separation/${encodeURIComponent(separation.id)}`, { decision });
        } catch (error) {
          throw Object.assign(error, { message: blockerNames[error?.code] || taskActionError(error) });
        }
        if (decision === 'separate' && result?.taskId) {
          navigate(getDirectoryId(), result.taskId);
          notice(t('airSeparatedCreated', { title: separation.targetTitle || '' }));
          return;
        }
        await refreshEntry();
        notice(decision === 'defer' ? t('airSepDeferred') : t('airSepKept'));
      });
    }

    function renderDelivery(value) {
      const attribution = value.attribution || {};
      const candidate = attribution.candidate;
      const separation = attribution.separation;
      const run = attribution.run;
      const integration = attribution.integration;
      const capacity = value.resource?.capacityReason;
      const pending = value.execution?.pending;
      const executionStatus = value.execution?.status || value.task?.runState || (value.execution?.busy ? 'running' : 'idle');
      const running = value.execution?.busy || ['starting', 'running', 'queued'].includes(executionStatus);
      const failed = ['error', 'failed', 'cancelled'].includes(executionStatus);
      const unstartedPlan = value.task?.recordType === 'planned' && !value.messages?.length && !run;
      const currentTitle = value.task.title;
      const targetTitle = separation?.targetTitle || candidate?.title || candidate?.taskName || t('airAttrSuggestedTask');
      const card = $('delivery-card');
      card.hidden = false;

      let eyebrow = t('airAttrEyebrowTurnState');
      let title = t('airAttrTurnRecorded');
      let text = t('airAttrTurnRecordedText');
      const legacyStage = integration?.baselineCurrent ? 3 : integration ? 2
        : run?.outcome === 'succeeded' && !run.pendingInput ? 1 : 0;
      const deliverySteps = Array.isArray(attribution.steps) && attribution.steps.length
        ? attribution.steps.slice(0, 4).map((step, index) => ({
          key: step.key || String(index), label: step.label || DELIVERY_STEP_FALLBACKS[index],
          status: ['done', 'pending', 'blocked', 'skipped'].includes(step.status) ? step.status : 'pending',
        }))
        : DELIVERY_STEP_FALLBACKS.map((stepLabel, index) => ({
          key: String(index), label: stepLabel, status: index < legacyStage ? 'done' : 'pending',
        }));

      if (capacity) {
        eyebrow = t('airAttrEyebrowResources');
        title = t('airAttrCapacityTitle', { state: label(capacity) });
        text = t('airAttrCapacityText');
      } else if (pending) {
        eyebrow = t('airAttrEyebrowPending');
        title = t('airAttrPendingTitle');
        text = t('airAttrPendingText');
      } else if (candidate?.state === 'stale' && !separation) {
        eyebrow = t('airAttrEyebrowStale');
        title = t('airAttrStaleTitle');
        text = t('airAttrStaleText');
      } else if (separation?.state === 'separated') {
        eyebrow = t('airAttrEyebrowSeparated');
        title = t('airAttrSeparatedTitle', { title: targetTitle });
        text = t('airAttrSeparatedText');
      } else if (separation?.state === 'kept') {
        eyebrow = t('airAttrEyebrowKept');
        title = t('airAttrKeptTitle');
        text = t('airAttrKeptText');
      } else if (separation) {
        eyebrow = separation.phase === 'blocked' ? t('airAttrEyebrowSepBlocked') : t('airAttrEyebrowSepSuggest');
        title = separation.phase === 'blocked' ? t('airAttrSepBlockedTitle', { title: targetTitle }) : t('airAttrSepSuggestTitle', { title: targetTitle });
        const firstBlocker = attribution.blockers?.find(reason => reason !== 'separation_application_required');
        text = separation.phase === 'blocked'
          ? (blockerNames[firstBlocker] || separation.lastError?.message || t('airAttrSepBlockedFallback'))
          : t('airAttrSepSuggestText');
      } else if (candidate && running) {
        eyebrow = t('airAttrEyebrowRunning');
        title = t('airAttrRunningTitle');
        text = t('airAttrRunningText', { target: targetTitle, current: currentTitle });
      } else if (candidate && (run?.outcome !== 'succeeded' || run?.pendingInput)) {
        eyebrow = t('airAttrEyebrowNotEligible');
        title = t('airAttrNotEligibleTitle');
        text = t('airAttrNotEligibleText', { target: targetTitle });
      } else if (candidate && !integration) {
        eyebrow = t('airAttrEyebrowAwaitDelivery');
        title = t('airAttrSuggestTitle', { title: targetTitle });
        text = t('airAttrAwaitDeliveryText');
      } else if (candidate && !integration?.baselineCurrent) {
        eyebrow = t('airAttrEyebrowDeliveryRecheck');
        title = t('airAttrSuggestTitle', { title: targetTitle });
        text = t('airAttrDeliveryRecheckText');
      } else if (candidate) {
        eyebrow = t('airAttrEyebrowDeliveryVerified');
        title = t('airAttrVerifiedWaitingTitle', { title: targetTitle });
        text = t('airAttrDeliveryVerifiedText');
      } else if (running) {
        eyebrow = t('airAttrEyebrowRunning');
        title = t('airAttrExecutingTitle');
        text = t('airAttrExecutingText');
      } else if (failed || (run && run.outcome !== 'succeeded')) {
        eyebrow = t('airAttrEyebrowTurnFailed');
        title = t('airAttrTurnFailedTitle');
        text = t('airAttrTurnFailedText');
      } else if (run) {
        eyebrow = t('airAttrEyebrowTurnResult');
        title = integration ? t('airAttrRunOkIntegrated') : t('airAttrRunOkKept');
        text = integration ? t('airAttrRunOkIntegratedText') : t('airAttrRunOkKeptText');
      } else {
        eyebrow = unstartedPlan ? t('airAttrEyebrowPlanned') : t('airAttrEyebrowNextStep');
        title = unstartedPlan ? t('airAttrPlanNotRun') : t('airAttrTaskReady');
        text = unstartedPlan ? t('airAttrPlanNotRunText') : t('airAttrTaskReadyText');
      }

      $('delivery-eyebrow').textContent = eyebrow;
      $('delivery-title').textContent = title;
      $('delivery-text').textContent = text;
      const summary = $('task-state');
      const separationPending = separation && !['kept', 'separated'].includes(separation.state);
      const attention = !!(capacity || pending || candidate || separationPending || failed);
      summary.classList.toggle('attention', attention);
      const thirdClass = capacity ? 'ts-cap' : candidate || separationPending ? 'ts-attr' : null;
      renderStateSummary(summary, [...taskStateSegments(value),
        capacity ? label(capacity) : separationPending ? t('airAttrSepPending') : candidate ? t('airAttrPendingVerify') : ''], [...stateClasses, thirdClass]);
      summary.title = t('airAttrSummaryTitle', { title, text });
      $('delivery-destination').textContent = separation?.state === 'separated' && separation.targetTaskId === value.task.id
        ? t('airAttrDestinationSeparated', { title: currentTitle })
        : t('airAttrDestinationNext', { title: currentTitle });
      const steps = [...$('delivery-steps').children];
      steps.forEach((step, index) => {
        const item = deliverySteps[index] || { label: step.textContent, status: 'pending' };
        step.textContent = item.label;
        step.dataset.step = item.key;
        for (const name of ['done', 'current', 'blocked', 'skipped']) step.classList.remove(name);
        if (item.status === 'done') step.classList.add('done');
        else if (item.status === 'blocked') step.classList.add('blocked');
        else if (item.status === 'skipped') step.classList.add('skipped');
        else if (deliverySteps.slice(0, index).every(previous => ['done', 'skipped'].includes(previous.status))) step.classList.add('current');
      });
      const actions = [];
      if (integration) actions.unshift(actionButton(t('airReconcileDelivery'), reconcileDelivery, 'reconcile'));
      if (['kept', 'separated'].includes(separation?.state) && separation.targetTaskId && separation.targetTaskId !== value.task.id) {
        actions.push(actionButton(separation.state === 'separated' ? t('airOpenSeparatedTask') : t('airOpenRelatedTask'),
          () => navigate(getDirectoryId(), separation.targetTaskId), 'open-separated'));
      }
      if (separation?.state === 'kept' && separation.targetTaskId === value.task.id && value.sessionId) {
        actions.push(actionButton(t('airCheckoutSeparateSession'),
          () => decideSeparation(value, separation, 'separate'), 'separation-accept'));
      }
      if (separation && !['kept', 'separated'].includes(separation.state)
          && separation.sourceTaskId === value.task.id && value.sessionId) {
        actions.push(actionButton(separation.phase === 'blocked' ? t('airRetryCheckout') : t('airCheckoutSeparateSession'),
          () => decideSeparation(value, separation, 'separate'), 'separation-accept'));
        actions.push(actionButton(t('airSepDefer'),
          () => decideSeparation(value, separation, 'defer'), 'separation-defer'));
        actions.push(actionButton(t('airSepKeep'),
          () => decideSeparation(value, separation, 'keep'), 'separation-keep'));
      }
      $('delivery-actions').replaceChildren(...actions);
    }

    function candidateBlockers(value) {
      const blockers = value.attribution?.blockers;
      if (Array.isArray(blockers)) return blockers;
      return value.attribution?.candidate?.blockers || [];
    }

    function renderDetails(value) {
      const attribution = value.attribution || {};
      const roleText = value.roleBindings
        ? (value.roleBindings.bindings.map(binding => binding.name).join(t('airRoleSeparator')) || t('airNoAttachedRoles')) + t('airRoleVersion', { n: value.roleBindings.version })
        : value.configuration.rolePresetId || t('airTaskConfig');
      const groups = [
        detailGroup(t('airDetailPlanLifecycle'), [
          [t('airDetailTaskId'), value.task.id],
          [t('airDetailTaskType'), value.task.recordType === 'planned' ? t('airDirStatPlanned') : t('airDetailTaskTypeExec')],
          [t('airDetailStage'), value.task.recordType === 'planned' ? label(value.task.workflowStage) || t('airStageInbox') : '—'],
          [t('airDetailStatus'), label(value.task.status || value.status)],
          [t('airDetailAccess'), value.readOnly ? t('airDetailReadOnly') : t('airDetailWritable')],
        ]),
        detailGroup(t('airDetailCodeDelivery'), [
          [t('airDetailTurnResult'), attribution.run ? `${label(attribution.run.outcome)}${attribution.run.pendingInput ? t('airDetailWaitingAnswer') : ''}` : t('airDetailNoTurnResult')],
          [t('airDetailCodeRevision'), attribution.run?.codeObserved ? t('airDetailCodeObserved') : t('airDetailUnverified')],
          [t('airDetailDeliveryState'), attribution.integration ? (attribution.integration.baselineCurrent ? t('airDetailMergedValid') : t('airDetailMergeRecheck')) : t('airDetailNoMergeProof')],
          [t('airDetailSourceSite'), attribution.barrier ? t('airDetailWriterStopped') : t('airDetailNoBarrier')],
          [t('airDetailAttribution'), attribution.application ? t('airDetailCheckedOut', { id: attribution.separation?.targetTaskId || '' })
            : attribution.separation?.state === 'kept' ? t('airDetailSplitKept')
              : attribution.separation ? t('airDetailSplitPending') : attribution.steps?.[3]?.status === 'done' ? t('airDetailLockedAtAdmission') : t('airDetailUnverified')],
        ]),
        detailGroup(t('airDetailRolesContext'), [
          [t('airDetailRoleAttachments'), roleText],
          [t('airDetailEffectScope'), t('airDetailNextMessageOnly')],
          [t('airDetailNativeContext'), t('airDetailRoleKeepsHistory')],
        ]),
        detailGroup(t('airDetailResources'), [
          [t('airDetailDirectory'), value.resource.path || t('airDetailPreparedOnFirstRun')],
          [t('airDetailBranch'), value.resource.branch || t('airDetailNotCreated')],
          [t('airDetailResourceState'), resourceText(value.resource)],
          [t('airDetailRunSource'), value.sessionId],
        ]),
      ];
      if (value.task.description || value.task.acceptanceCriteria) {
        const plan = node('div', null, 'detail-plan-copy');
        if (value.task.description) plan.append(node('strong', t('airDetailTaskDescription')), node('p', value.task.description));
        if (value.task.acceptanceCriteria) plan.append(node('strong', t('airDetailAcceptance')), node('p', value.task.acceptanceCriteria));
        groups[0].append(plan);
      }
      const blockers = candidateBlockers(value);
      if (blockers.length) {
        const list = node('ul');
        blockers.forEach(reason => list.append(node('li', blockerNames[reason] || reason)));
        groups[1].append(list);
      }
      const actions = node('div', null, 'detail-actions');
      if (attribution.integration) actions.append(actionButton(t('airReconcileMergeRecord'), reconcileDelivery, 'reconcile'));
      if (value.roleBindings && !value.readOnly) {
        actions.append(actionButton(t('airEditRoleContext'), () => window.MultiCCAirRoles.open({ taskId: getTaskId(), roleBindings: value.roleBindings, api, onSaved: refreshEntry })));
      }
      const lifecycleStatus = value.task.status || value.status;
      actions.append(lifecycleStatus === 'archived'
        ? actionButton(t('airRestoreTask'), () => archiveTask(false), 'restore')
        : actionButton(t('airArchiveTask'), () => archiveTask(true), 'archive'));
      if (!value.readOnly) actions.append(actionButton(t('airMoveToOtherDir'), openMoveDialog, 'move'));
      const removeAction = actionButton(t('airDeleteTask'), deleteTask, 'delete');
      removeAction.classList.add('danger');
      actions.append(removeAction);
      if (actions.childElementCount) groups[groups.length - 1].append(actions);
      $('task-detail-groups').replaceChildren(...groups);
      window.MultiCCAirDetailMessages.render($('task-detail-messages'), value, api, t);
    }

    return {
      deleteTask,
      deleteTaskById,
      openMoveDialog,
      openTaskTitleDialog,
      renderDelivery,
      renderDetails,
    };
  }

  root.MultiCCAirTaskInspector = { create };
})(window);
