(function initChatEmployeeMention(root) {
  'use strict';

  const doc = root.document;
  const input = doc && doc.getElementById('input');
  const bar = doc && doc.getElementById('input-bar');
  if (!input || !bar || !root.MultiCCApi) return;

  const panel = doc.createElement('div');
  panel.className = 'chat-employee-mention';
  panel.hidden = true;
  panel.setAttribute('role', 'listbox');
  panel.setAttribute('aria-label', '虚拟员工 / Virtual employees');
  doc.body.appendChild(panel);
  let employees = [];
  let active = -1;
  let request = 0;
  let openAt = -1;
  let current = null;

  function queryAtCursor() {
    if (input.selectionStart !== input.selectionEnd) return null;
    const before = input.value.slice(0, input.selectionStart);
    const at = before.lastIndexOf('@');
    if (at < 0 || (at && !/[\s\p{Script=Han}，。！？、：；（）,.!?;:()\[\]{}]/u.test(before[at - 1]))) return null;
    const query = before.slice(at + 1);
    if (/[\n\r@]/u.test(query)) return null;
    return { at, query };
  }

  function close() {
    panel.hidden = true;
    panel.replaceChildren();
    current = null;
    active = -1;
  }

  function place() {
    const rect = bar.getBoundingClientRect();
    panel.style.left = `${Math.max(8, rect.left)}px`;
    panel.style.width = `${Math.min(360, rect.width, root.innerWidth - 16)}px`;
    panel.style.bottom = `${Math.max(0, root.innerHeight - rect.top + 6)}px`;
  }

  function select(employee) {
    const match = queryAtCursor();
    if (!match || !current || match.at !== current.at) return;
    const end = input.selectionStart;
    const replacement = `@${employee.name} `;
    input.setRangeText(replacement, match.at, end, 'end');
    openAt = -1;
    close();
    input.focus();
    input.dispatchEvent(new Event('input', { bubbles: true }));
  }

  function render() {
    const match = queryAtCursor();
    if (!match) { openAt = -1; close(); return; }
    current = match;
    const query = match.query.toLocaleLowerCase();
    const matches = employees.filter(emp => emp.name.toLocaleLowerCase().startsWith(query)).slice(0, 20);
    if (!matches.length) { close(); return; }
    const counts = new Map();
    for (const emp of employees) counts.set(emp.name, (counts.get(emp.name) || 0) + 1);
    panel.replaceChildren();
    active = -1;
    const english = root.getLang?.() === 'en';
    const heading = doc.createElement('div');
    heading.className = 'chat-employee-mention__heading';
    heading.textContent = english ? 'Mention a virtual employee' : '提及虚拟员工';
    panel.appendChild(heading);
    for (const emp of matches) {
      const duplicate = counts.get(emp.name) > 1;
      const button = doc.createElement('button');
      button.type = 'button';
      button.className = 'chat-employee-mention__option';
      button.setAttribute('role', 'option');
      button.disabled = duplicate;
      const name = doc.createElement('span');
      name.textContent = `${emp.avatar || '👤'} ${emp.name}`;
      button.appendChild(name);
      if (duplicate || emp.title) {
        const detail = doc.createElement('small');
        detail.textContent = duplicate ? (english ? 'Duplicate name — rename first' : '名称重复，请先修改员工名称') : emp.title;
        button.appendChild(detail);
      }
      button.addEventListener('pointerdown', event => event.preventDefault());
      button.addEventListener('click', () => select(emp));
      panel.appendChild(button);
    }
    panel.hidden = false;
    place();
  }

  async function update() {
    const match = queryAtCursor();
    if (!match) { openAt = -1; close(); return; }
    if (openAt !== match.at) {
      openAt = match.at;
      const version = ++request;
      employees = [];
      close();
      try {
        const result = await root.MultiCCApi.json('/api/employees');
        if (version !== request || openAt !== match.at) return;
        employees = (Array.isArray(result?.employees) ? result.employees : [])
          .filter(emp => emp && !emp.archivedAt && typeof emp.name === 'string' && emp.name);
      } catch (_) { if (version === request) close(); return; }
    }
    render();
  }

  input.addEventListener('input', update);
  input.addEventListener('click', update);
  input.addEventListener('keydown', event => {
    if (panel.hidden || event.isComposing) return;
    const choices = Array.from(panel.querySelectorAll('button:not(:disabled)'));
    if (event.key === 'Escape') {
      event.preventDefault(); event.stopImmediatePropagation(); close();
    } else if (choices.length && (event.key === 'ArrowDown' || event.key === 'ArrowUp')) {
      event.preventDefault(); event.stopImmediatePropagation();
      active = (active + (event.key === 'ArrowDown' ? 1 : -1) + choices.length) % choices.length;
      choices.forEach((item, i) => item.setAttribute('aria-selected', String(i === active)));
      choices[active].scrollIntoView({ block: 'nearest' });
    } else if (active >= 0 && (event.key === 'Enter' || event.key === 'Tab')) {
      event.preventDefault(); event.stopImmediatePropagation(); choices[active]?.click();
    } else if (event.key === 'Enter') {
      root.setTimeout(() => { if (!input.value) { openAt = -1; close(); } }, 0);
    }
  }, true);
  doc.addEventListener('pointerdown', event => {
    if (event.target !== input && !panel.contains(event.target)) { openAt = -1; request++; close(); }
  });
  root.addEventListener('resize', () => { if (!panel.hidden) place(); });
  root.addEventListener('scroll', () => { if (!panel.hidden) place(); }, true);
})(window);
