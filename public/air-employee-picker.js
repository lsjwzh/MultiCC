'use strict';

// 独立轻量模块：在 #quick-task-form 顶栏「＋ 角色」旁并列挂载可选的「指派虚拟员工」胶囊（拍板 2-A），
// 避免向已达 2999 行的 public/air.js 堆代码。
(function initAirEmployeePicker(root) {
  if (!root || !root.document) return;
  const document = root.document;
  let cache = [];
  let loaded = false;
  let currentId = '';
  let selectEl = null;
  let hintEl = null;
  let loadVersion = 0;

  function setCache(list) {
    cache = Array.isArray(list) ? list.filter(e => !e.archivedAt) : [];
    loaded = true;
    syncOptions();
  }

  async function ensureLoaded() {
    if (loaded) return;
    const version = ++loadVersion;
    try {
      let body;
      if (root.MultiCCAirQuickMachine?.selected?.()) {
        body = await root.MultiCCAirQuickMachine.request('/api/employees');
      } else {
        const res = await fetch(root.multiccScopedUrl ? root.multiccScopedUrl('/api/employees') : '/api/employees', { credentials: 'same-origin', cache: 'no-store' });
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        body = await res.json();
      }
      if (version === loadVersion) setCache(body?.employees || []);
    } catch (_) {
      if (version !== loadVersion) return;
      loaded = false;
      if (hintEl) { hintEl.textContent = t('airEmpLoadFail'); hintEl.hidden = false; }
    }
  }

  function syncHint() {
    if (!hintEl) return;
    const emp = cache.find(e => e.id === currentId);
    if (!emp) {
      hintEl.hidden = true;
      hintEl.textContent = '';
      return;
    }
    const skills = emp.skillsPolicy === 'allowlist' ? String((emp.allowedSkills || []).length) : t('airEmpSkillsAll');
    const locks = String((emp.resourceLocks || []).length);
    hintEl.textContent = t('airEmpLoadoutHint', { name: `${emp.avatar || '👤'} ${emp.name}`, skills, locks });
    hintEl.hidden = false;
  }

  function syncOptions() {
    if (!selectEl) return;
    const prev = currentId;
    selectEl.replaceChildren();
    selectEl.append(new Option(`👤 ${t('airEmpPickerNone')}`, ''));
    for (const emp of cache) {
      selectEl.append(new Option(`${emp.avatar || '👤'} ${emp.name}${emp.title ? ` · ${emp.title}` : ''}`, emp.id));
    }
    selectEl.value = cache.some(e => e.id === prev) ? prev : '';
    currentId = selectEl.value;
    syncHint();
  }

  function mount() {
    const aux = document.querySelector('#quick-task-form .mc-composer__aux');
    if (!aux || selectEl) return;
    selectEl = document.createElement('select');
    selectEl.id = 'quick-employee-pill';
    selectEl.className = 'mc-composer__pill mc-composer__pill--employee';
    selectEl.setAttribute('aria-label', t('airEmpPickerLabel'));
    selectEl.style.width = 'auto';
    selectEl.style.maxWidth = '210px';
    selectEl.onfocus = () => { void ensureLoaded(); };
    selectEl.onchange = () => {
      currentId = selectEl.value || '';
      syncHint();
    };
    const roleBtn = document.getElementById('quick-role-pill');
    if (roleBtn && roleBtn.parentNode === aux) aux.insertBefore(selectEl, roleBtn);
    else aux.append(selectEl);

    hintEl = document.createElement('div');
    hintEl.id = 'quick-employee-loadout';
    hintEl.hidden = true;
    hintEl.style.cssText = 'font-size:11.5px;padding:5px 9px;border-radius:8px;background:#f7f6ff;border:1px dashed #c4bdff;color:#4338ca;margin-top:4px;';
    aux.insertAdjacentElement('afterend', hintEl);

    syncOptions();
    void ensureLoaded();
  }

  root.addEventListener?.('air:quick-machine-changed', () => {
    loadVersion++; loaded = false; cache = []; currentId = ''; syncOptions(); void ensureLoaded();
  });

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', mount);
  else mount();

  root.MultiCCAirEmployeePicker = {
    mount,
    setCache: list => {
      if (!root.MultiCCAirQuickMachine?.selected?.()) {
        loadVersion++;
        setCache(list);
      }
    },
    list: () => cache,
    selectedId: () => currentId || null,
    reset() {
      currentId = '';
      if (selectEl) selectEl.value = '';
      syncHint();
    },
  };
})(typeof window !== 'undefined' ? window : globalThis);
