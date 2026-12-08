(function (root) {
  'use strict';

  const isScheduledTask = task => Boolean(task?.scheduled || task?.cronJobId);

  function fillTaskTitle(element, task, fallback = '') {
    const title = task?.title || fallback;
    if (isScheduledTask(task)) {
      const paused = task.scheduleEnabled === false;
      const icon = document.createElement('span');
      icon.className = paused ? 'task-schedule-icon is-paused' : 'task-schedule-icon';
      icon.textContent = '⏰';
      icon.setAttribute('aria-hidden', 'true');
      icon.title = root.t(paused ? 'airSchedulePaused' : 'airScheduledTasks');
      const clean = String(title || '').replace(/^⏰\uFE0F?\s*/, '');
      element.replaceChildren(icon, document.createTextNode(clean || title));
    } else {
      element.textContent = title;
    }
    return element;
  }

  function taskTitleNode(tag, task, fallback = '', className = '') {
    const element = document.createElement(tag);
    if (className) element.className = className;
    return fillTaskTitle(element, task, fallback);
  }

  function applyTaskTitleEditing(element, task, taskId) {
    const editable = Boolean(taskId && task);
    element.classList.toggle('editable', editable);
    if (editable) {
      element.title = root.t('airTitleEditHint');
      element.tabIndex = 0;
      element.setAttribute('aria-keyshortcuts', 'Enter F2');
      element.setAttribute('aria-label', root.t('airTitleEditAria', { title: task.title }));
    } else {
      element.removeAttribute('title');
      element.removeAttribute('tabindex');
      element.removeAttribute('aria-keyshortcuts');
      element.removeAttribute('aria-label');
    }
  }

  root.MultiCCAirTaskTitle = { isScheduledTask, fillTaskTitle, taskTitleNode, applyTaskTitleEditing };
})(window);
