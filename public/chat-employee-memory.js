(function () {
  'use strict';
  let context = null;
  let activeEmployee = null;
  let activeSession = null;

  function attach(node) {
    if (!activeEmployee || !node.matches('.msg.assistant[data-msg-id][data-raw-text]')
        || node.dataset.shellInterim === '1' || node.querySelector('.msg-employee-memory')) return;
    const config = context;
    const employee = activeEmployee;
    const session = activeSession;
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'msg-employee-memory';
    button.textContent = config.translate('airEmpRemember');
    button.onclick = () => {
      const dialog = document.createElement('dialog');
      const form = document.createElement('form');
      const input = document.createElement('textarea');
      const actions = document.createElement('div');
      const save = document.createElement('button');
      const cancel = document.createElement('button');
      dialog.className = 'employee-memory-dialog';
      dialog.setAttribute('aria-label', button.textContent);
      input.setAttribute('aria-label', button.textContent);
      input.value = node.dataset.rawText || '';
      input.rows = 7;
      input.required = true;
      cancel.type = 'button';
      cancel.textContent = config.translate('airEmpCancel');
      cancel.onclick = () => dialog.close();
      save.type = 'submit';
      save.textContent = config.translate('airEmpSave');
      actions.append(cancel, save);
      form.append(input, actions);
      dialog.append(form);
      dialog.addEventListener('close', () => dialog.remove(), { once: true });
      form.onsubmit = async event => {
        event.preventDefault();
        const content = input.value.trim();
        if (!content || activeEmployee !== employee || activeSession !== session) return;
        save.disabled = true;
        try {
          await config.save(content);
          button.textContent = config.translate('airEmpMemorySaved');
          button.disabled = true;
          dialog.close();
        } catch (error) {
          config.notify(error.message);
        } finally {
          save.disabled = false;
        }
      };
      document.body.append(dialog);
      dialog.showModal();
    };
    node.append(button);
  }

  function sync(employee, config) {
    const session = config.sessionId || null;
    if (activeEmployee === (employee || null) && activeSession === session) {
      context = config;
      return;
    }
    activeEmployee = employee || null;
    activeSession = session;
    context = config;
    config.messagesEl.querySelectorAll('.msg-employee-memory').forEach(button => button.remove());
    if (activeEmployee) config.messagesEl.querySelectorAll('.msg.assistant[data-msg-id]').forEach(attach);
  }

  window.MultiCCChatEmployeeMemory = { attach, sync };
})();
