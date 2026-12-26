'use strict';

(function installChatModals(root) {
  const SHARE_BASE_SELECT_STYLE = 'flex:1;min-width:180px;background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:12px;padding:7px 9px;';
  const SHARE_MODE_BUTTON_STYLE = 'background:var(--chat-soft);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-blue);font-size:12px;padding:6px 10px;cursor:pointer;';

  function memoryToText(m) {
    if (Array.isArray(m)) {
      return m.map(e => (e && typeof e.text === 'string') ? e.text : (typeof e === 'string' ? e : ''))
        .filter(Boolean).join('\n');
    }
    return typeof m === 'string' ? m : '';
  }

  function create(deps) {
    const {
      document, navigator, fetch, tt, withToken, chatApi, chatLiveUi, addSystemMsg,
      multiccMountBaseUrlSelect, getSessionName, updateMemoryBtn,
      handoffButtonsHtml, openHandoffExport, openHandoffImport,
    } = deps;

    let agentPresetIndexCache = null;

    async function fetchAgentPresetIndex() {
      if (agentPresetIndexCache) return agentPresetIndexCache;
      try {
        const res = await fetch(withToken('/api/agent-presets'));
        if (!res.ok) return null;
        agentPresetIndexCache = await res.json();
        return agentPresetIndexCache;
      } catch (_) { return null; }
    }

    async function fetchAgentPresetPrompt(id) {
      try {
        const res = await fetch(withToken('/api/agent-presets/' + encodeURIComponent(id)));
        if (!res.ok) return null;
        const d = await res.json();
        return d.prompt || null;
      } catch (_) { return null; }
    }

    function showRolePromptEditor(current) {
      return new Promise((resolve) => {
        const overlay = document.createElement('div');
        overlay.style.cssText = 'position:fixed;inset:0;background:var(--chat-overlay);z-index:10000;display:flex;align-items:center;justify-content:center;padding:16px;';
        const box = document.createElement('div');
        box.style.cssText = 'background:var(--chat-surface);border:1px solid var(--chat-line);border-radius:12px;padding:18px;width:560px;max-width:94vw;';
        const msg = document.createElement('div');
        msg.style.cssText = 'font-size:14px;color:var(--chat-text);line-height:1.6;margin-bottom:10px;';
        msg.textContent = tt('rolePrompt');
        box.appendChild(msg);

        const presetRow = document.createElement('div');
        presetRow.style.cssText = 'display:flex;align-items:center;gap:8px;margin-bottom:10px;';
        const presetLabel = document.createElement('span');
        presetLabel.textContent = tt('rolePresets');
        presetLabel.style.cssText = 'font-size:12px;color:var(--chat-muted);white-space:nowrap;';
        const presetSel = document.createElement('select');
        presetSel.style.cssText = 'flex:1;min-width:0;background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:13px;padding:7px 10px;outline:none;';
        const ph = document.createElement('option');
        ph.value = ''; ph.textContent = tt('rolePresets');
        presetSel.appendChild(ph);
        presetRow.appendChild(presetLabel);
        presetRow.appendChild(presetSel);
        box.appendChild(presetRow);
        fetchAgentPresetIndex().then((idx) => {
          if (!idx) { ph.textContent = tt('rolePresetsFailed'); return; }
          ph.textContent = tt('rolePresets');
          const presets = idx.presets || [];
          const byId = {};
          for (const p of presets) byId[p.id] = p;
          const feat = (idx.featured || []).map((id) => byId[id]).filter(Boolean);
          if (feat.length) {
            const og = document.createElement('optgroup'); og.label = '⭐ 推荐';
            for (const p of feat) {
              const o = document.createElement('option');
              o.value = p.id; o.textContent = `${p.emoji || ''} ${p.name}`.trim();
              og.appendChild(o);
            }
            presetSel.appendChild(og);
          }
          for (const c of (idx.categories || [])) {
            const items = presets.filter((x) => x.category === c.key);
            if (!items.length) continue;
            const og = document.createElement('optgroup'); og.label = c.label || c.key;
            for (const p of items) {
              const o = document.createElement('option');
              o.value = p.id; o.textContent = `${p.emoji || ''} ${p.name}`.trim();
              og.appendChild(o);
            }
            presetSel.appendChild(og);
          }
        });
        presetSel.addEventListener('change', async () => {
          const id = presetSel.value;
          presetSel.value = '';
          if (!id) return;
          presetSel.disabled = true;
          const prompt = await fetchAgentPresetPrompt(id);
          presetSel.disabled = false;
          if (prompt) { ta.value = prompt; ta.focus(); }
          else addSystemMsg(tt('rolePresetsFailed'));
        });

        const ta = document.createElement('textarea');
        ta.value = current || '';
        ta.placeholder = tt('rolePlaceholder');
        ta.rows = 8;
        ta.style.cssText = 'width:100%;box-sizing:border-box;background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:13px;line-height:1.5;padding:10px;outline:none;resize:vertical;margin-bottom:6px;font-family:inherit;';
        box.appendChild(ta);

        const hint = document.createElement('div');
        hint.style.cssText = 'font-size:12px;color:var(--chat-muted);margin-bottom:12px;';
        hint.textContent = tt('rolePromptDesc');
        box.appendChild(hint);

        const row = document.createElement('div');
        row.style.cssText = 'display:flex;gap:8px;justify-content:flex-end;';
        const cancel = document.createElement('button');
        cancel.textContent = tt('cancel');
        cancel.style.cssText = 'background:var(--chat-soft);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:13px;padding:6px 14px;cursor:pointer;';
        const ok = document.createElement('button');
        ok.textContent = tt('save');
        ok.style.cssText = 'background:#238636;border:1px solid #2ea043;border-radius:6px;color:#fff;font-size:13px;padding:6px 14px;cursor:pointer;';
        row.appendChild(cancel); row.appendChild(ok);
        box.appendChild(row);
        overlay.appendChild(box);
        document.body.appendChild(overlay);

        const close = (result) => { document.removeEventListener('keydown', onKey, true); overlay.remove(); resolve(result); };
        const accept = () => {
          if (ta.value.length > 8000) { addSystemMsg(tt('roleTooLong', { n: 8000 })); return; }
          close(ta.value);
        };
        const reject = () => close(null);
        function onKey(e) {
          if (e.key === 'Escape') { e.preventDefault(); reject(); }
          else if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) { e.preventDefault(); accept(); }
        }
        ok.onclick = accept;
        cancel.onclick = reject;
        overlay.onclick = (e) => { if (e.target === overlay) reject(); };
        document.addEventListener('keydown', onKey, true);
        setTimeout(() => ta.focus(), 0);
      });
    }

    async function openMemoryEditor() {
      const sessionName = getSessionName();
      let data;
      try {
        data = await chatApi.json(withToken(`/api/sessions/${encodeURIComponent(sessionName)}/memory`));
      } catch (e) { addSystemMsg(tt('memSaveFailed') + ': ' + chatApi.errorText(e)); return; }

      const model = {
        own:    { dir: (data.own && data.own.dir) || '', primary: (data.own && data.own.primary) || 'CLAUDE.md', files: {} },
        shared: { dir: (data.shared && data.shared.dir) || '', files: {} },
      };
      ((data.own && data.own.files) || []).forEach(f => { model.own.files[f.name] = f.content; });
      ((data.shared && data.shared.files) || []).forEach(f => { model.shared.files[f.name] = f.content; });

      let scope = 'own';
      let curName = (model.own.primary in model.own.files) ? model.own.primary : (Object.keys(model.own.files).sort()[0] || model.own.primary);
      if (!(curName in model.own.files)) model.own.files[curName] = '';

      const overlay = document.createElement('div');
      overlay.style.cssText = 'position:fixed;inset:0;background:var(--chat-overlay);z-index:10000;display:flex;align-items:center;justify-content:center;padding:16px;';
      const box = document.createElement('div');
      box.style.cssText = 'background:var(--chat-surface);border:1px solid var(--chat-line);border-radius:10px;padding:16px;width:min(680px,95vw);max-height:88vh;display:flex;flex-direction:column;gap:10px;';

      const title = document.createElement('div');
      title.style.cssText = 'color:var(--chat-heading);font-size:14px;font-weight:600;';
      title.textContent = tt('memTitle');
      const msg = document.createElement('div');
      msg.style.cssText = 'color:var(--chat-muted);font-size:12px;line-height:1.5;';
      msg.textContent = tt('memIntro');

      const tabs = document.createElement('div');
      tabs.style.cssText = 'display:flex;gap:6px;';
      const tabOwn = document.createElement('button');
      const tabShared = document.createElement('button');
      const tabStyle = (a) => `background:${a?'#1f6feb':'var(--chat-soft)'};border:1px solid ${a?'#388bfd':'var(--chat-line)'};border-radius:6px;color:${a?'#fff':'var(--chat-text)'};font-size:12px;padding:5px 12px;cursor:pointer;`;
      tabOwn.textContent = tt('memScopeOwn');
      tabShared.textContent = tt('memScopeShared');

      const fileRow = document.createElement('div');
      fileRow.style.cssText = 'display:flex;gap:6px;align-items:center;';
      const sel = document.createElement('select');
      sel.style.cssText = 'flex:1;background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:12px;padding:5px;';
      const newBtn = document.createElement('button');
      newBtn.textContent = `＋${tt('create')}`;
      newBtn.style.cssText = 'background:var(--chat-soft);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:12px;padding:5px 10px;cursor:pointer;';
      const delBtn = document.createElement('button');
      delBtn.textContent = `🗑${tt('delete')}`;
      delBtn.style.cssText = 'background:var(--chat-soft);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-danger);font-size:12px;padding:5px 10px;cursor:pointer;';

      const ta = document.createElement('textarea');
      ta.style.cssText = 'width:100%;flex:1;min-height:240px;background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:13px;font-family:ui-monospace,monospace;padding:10px;resize:vertical;';
      const pathHint = document.createElement('div');
      pathHint.style.cssText = 'color:var(--chat-muted);font-size:11px;word-break:break-all;';

      const row = document.createElement('div');
      row.style.cssText = 'display:flex;gap:8px;justify-content:flex-end;';
      const closeBtn = document.createElement('button');
      closeBtn.textContent = tt('close');
      closeBtn.style.cssText = 'background:var(--chat-soft);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:13px;padding:6px 14px;cursor:pointer;';
      const saveBtn = document.createElement('button');
      saveBtn.textContent = tt('save');
      saveBtn.style.cssText = 'background:#238636;border:1px solid #2ea043;border-radius:6px;color:#fff;font-size:13px;padding:6px 14px;cursor:pointer;';
      row.appendChild(closeBtn); row.appendChild(saveBtn);

      tabs.appendChild(tabOwn); tabs.appendChild(tabShared);
      fileRow.appendChild(sel); fileRow.appendChild(newBtn); fileRow.appendChild(delBtn);
      box.appendChild(title); box.appendChild(msg); box.appendChild(tabs); box.appendChild(fileRow); box.appendChild(ta); box.appendChild(pathHint); box.appendChild(row);
      overlay.appendChild(box); document.body.appendChild(overlay);

      const defName = (s) => s === 'own' ? (model.own.primary || 'CLAUDE.md') : 'README.md';
      function commit() { if (curName) model[scope].files[curName] = ta.value; }
      function renderTabs() { tabOwn.style.cssText = tabStyle(scope === 'own'); tabShared.style.cssText = tabStyle(scope === 'shared'); }
      function renderFiles() {
        if (!Object.keys(model[scope].files).length) model[scope].files[defName(scope)] = '';
        const names = Object.keys(model[scope].files).sort();
        if (!(curName in model[scope].files)) curName = names[0];
        sel.innerHTML = '';
        names.forEach(n => { const o = document.createElement('option'); o.value = n; o.textContent = n; sel.appendChild(o); });
        sel.value = curName;
        ta.value = model[scope].files[curName] || '';
        pathHint.textContent = (model[scope].dir || '') + '/' + curName;
      }
      function switchScope(s) {
        commit(); scope = s;
        const names = Object.keys(model[scope].files).sort();
        curName = names[0] || defName(s);
        if (!(curName in model[scope].files)) model[scope].files[curName] = '';
        renderTabs(); renderFiles();
      }

      tabOwn.onclick = () => switchScope('own');
      tabShared.onclick = () => switchScope('shared');
      sel.onchange = () => { commit(); curName = sel.value; ta.value = model[scope].files[curName] || ''; pathHint.textContent = (model[scope].dir || '') + '/' + curName; };
      newBtn.onclick = async () => {
        let n = ((await chatLiveUi.prompt(tt('memNewFileTitle'), '', {
          okText: tt('save'), cancelText: tt('cancel'),
        })) || '').trim();
        if (!n) return;
        if (!/\.md$/i.test(n)) n += '.md';
        if (!/^[\w.\- 一-龥]+\.md$/i.test(n)) { addSystemMsg(tt('memNameInvalid')); return; }
        commit();
        if (!(n in model[scope].files)) model[scope].files[n] = '';
        curName = n; renderFiles();
      };
      delBtn.onclick = async () => {
        if (!curName) return;
        if (!(await chatLiveUi.confirm(tt('memDeleteConfirm', { scope: scope === 'own' ? tt('memScopeOwn') : tt('memScopeShared'), name: curName }), { danger: true }))) return;
        try {
          await chatApi.json(withToken(`/api/sessions/${encodeURIComponent(getSessionName())}/memory`), {
            method: 'DELETE', json: { scope, name: curName },
          });
        } catch (e) { addSystemMsg(tt('memDeleteFailed') + ': ' + chatApi.errorText(e)); return; }
        delete model[scope].files[curName];
        curName = Object.keys(model[scope].files).sort()[0] || '';
        renderFiles();
        addSystemMsg(tt('memDeleted'));
      };
      saveBtn.onclick = async () => {
        commit();
        if (!curName) { addSystemMsg(tt('memNoSelection')); return; }
        try {
          await chatApi.json(withToken(`/api/sessions/${encodeURIComponent(getSessionName())}/memory`), {
            method: 'PUT', json: { scope, name: curName, content: model[scope].files[curName] },
          });
          addSystemMsg(tt('memSaved', { scope: scope === 'own' ? tt('memScopeOwn') : tt('memScopeShared'), name: curName }));
          updateMemoryBtn();
        } catch (e) { addSystemMsg(tt('memSaveFailed') + ': ' + chatApi.errorText(e)); }
      };

      const close = () => { document.removeEventListener('keydown', onKey, true); overlay.remove(); };
      function onKey(e) {
        if (e.key === 'Escape') { e.preventDefault(); close(); }
        else if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) { e.preventDefault(); saveBtn.onclick(); }
      }
      closeBtn.onclick = close;
      overlay.onclick = (e) => { if (e.target === overlay) close(); };
      document.addEventListener('keydown', onKey, true);

      renderTabs(); renderFiles();
      setTimeout(() => ta.focus(), 0);
    }

    async function shareApi(method, p, body) {
      const sessionName = getSessionName();
      if (!sessionName) throw chatApi.errorFromPayload({
        code: 'SESSION_ID_MISSING', error: '未获取到会话标识（session id），请从管理面板进入此会话后再使用分享功能',
      });
      const options = { method };
      if (body !== undefined) options.json = body;
      return chatApi.json(withToken(`/api/sessions/${encodeURIComponent(sessionName)}${p}`), options);
    }

    function shareRow(s) {
      const lvl = s.type === 'messages'
        ? `📎 ${tt('shareMessages')} · ${s.messageCount || 0}`
        : (s.access === 'operate' ? tt('shareOperate') : tt('shareViewOnly'));
      const exp = s.expiresAt ? `，到期 ${new Date(s.expiresAt).toLocaleString()}` : '';
      return `<div class="share-row" data-token="${escapeHtml(s.token)}" style="border:1px solid var(--chat-line);border-radius:8px;padding:8px 10px;margin-bottom:8px;font-size:12px;">
        <div style="display:flex;gap:8px;align-items:center;margin-bottom:6px;"><b style="color:var(--chat-blue);">${escapeHtml(lvl)}</b><span style="color:var(--chat-muted);">${escapeHtml(exp)}</span></div>
        <div style="display:flex;gap:6px;align-items:center;"><input readonly value="${escapeHtml(s.url)}" style="flex:1;background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:11px;padding:5px 7px;font-family:var(--mono,monospace);"><button data-copy="${escapeHtml(s.url)}" style="background:var(--chat-soft);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:12px;padding:5px 10px;cursor:pointer;">${escapeHtml(tt('copy'))}</button><button data-del="${escapeHtml(s.token)}" style="background:var(--chat-danger-soft);border:1px solid var(--chat-danger-line);border-radius:6px;color:var(--chat-danger);font-size:12px;padding:5px 10px;cursor:pointer;">${escapeHtml(tt('revoke'))}</button></div>
      </div>`;
    }

    async function openMessagePicker() {
      const overlay = document.createElement('div');
      overlay.style.cssText = 'position:fixed;inset:0;background:var(--chat-overlay);z-index:10000;display:flex;align-items:center;justify-content:center;padding:16px;';
      const box = document.createElement('div');
      box.style.cssText = 'background:var(--chat-surface);border:1px solid var(--chat-line);border-radius:12px;padding:18px;width:620px;max-width:94vw;max-height:90vh;display:flex;flex-direction:column;color:var(--chat-text);';
      box.innerHTML = `
        <div style="font-size:15px;font-weight:600;margin-bottom:4px;">${tt('shareSelectedMessages')}</div>
        <div style="font-size:12px;color:var(--chat-muted);margin-bottom:10px;">${tt('shareSelectedMessagesHint')}</div>
        <div id="mp-list" style="flex:1;overflow:auto;border:1px solid var(--chat-line);border-radius:8px;padding:6px;margin-bottom:10px;min-height:120px;">${tt('loading')}</div>
        <div style="display:flex;gap:8px;align-items:center;flex-wrap:wrap;margin-bottom:8px;">
          <label style="font-size:12px;color:var(--chat-muted);display:flex;gap:4px;align-items:center;cursor:pointer;"><input type="checkbox" id="mp-all"> ${tt('selectAll')}</label>
          <span id="mp-count" style="font-size:12px;color:var(--chat-muted);">${tt('selectedCount', { n: 0 })}</span>
          <input id="mp-pw" placeholder="${tt('publicIfEmpty')}" style="flex:1;min-width:140px;background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:13px;padding:7px 9px;">
          <select id="mp-exp" style="background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:13px;padding:7px 9px;">
            <option value="0">${tt('neverExpires')}</option><option value="24">${tt('oneDay')}</option><option value="168">${tt('sevenDays')}</option></select>
          <select id="mp-base" disabled data-hint-id="mp-base-hint" style="${SHARE_BASE_SELECT_STYLE}"><option>读取可用地址…</option></select>
        </div>
        <div id="mp-base-hint" style="font-size:12px;color:var(--chat-warning);min-height:16px;margin-bottom:4px;"></div>
        <div id="mp-msg" style="font-size:12px;min-height:16px;margin-bottom:8px;"></div>
        <div style="display:flex;justify-content:flex-end;gap:8px;">
          <button id="mp-cancel" style="background:var(--chat-soft);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:13px;padding:6px 14px;cursor:pointer;">${tt('close')}</button>
          <button id="mp-go" style="background:#238636;border:1px solid #2ea043;border-radius:6px;color:#fff;font-size:13px;padding:6px 14px;cursor:pointer;">${tt('shareGenerate')}</button>
        </div>`;
      overlay.appendChild(box); document.body.appendChild(overlay);
      const close = () => overlay.remove();
      box.querySelector('#mp-cancel').onclick = close;
      overlay.onclick = (e) => { if (e.target === overlay) close(); };
      const listEl = box.querySelector('#mp-list'), countEl = box.querySelector('#mp-count'), msgEl = box.querySelector('#mp-msg');
      const baseSel = box.querySelector('#mp-base');
      multiccMountBaseUrlSelect(baseSel);
      const updateCount = () => { countEl.textContent = tt('selectedCount', { n: listEl.querySelectorAll('input[type=checkbox]:checked').length }); };

      let msgs = [];
      try {
        const d = await chatApi.json(withToken(`/api/sessions/${encodeURIComponent(getSessionName())}/history`));
        msgs = d.messages || [];
      } catch (e) { listEl.textContent = '加载失败：' + chatApi.errorText(e); return; }
      if (!msgs.length) { listEl.textContent = tt('noMessages'); return; }
      listEl.innerHTML = msgs.map((m, i) => {
        const who = m.role === 'user' ? '我' : 'AI';
        const preview = escapeHtml((m.content || '').replace(/\s+/g, ' ').slice(0, 120)) || (m.tools && m.tools.length ? `（${m.tools.length} 个工具调用）` : '（空）');
        return `<label style="display:flex;gap:8px;align-items:flex-start;padding:6px;border-bottom:1px solid var(--chat-soft);cursor:pointer;font-size:12px;">
          <input type="checkbox" data-i="${i}" style="margin-top:2px;">
          <span><b style="color:${m.role === 'user' ? 'var(--chat-blue)' : 'var(--chat-text)'}">${who}</b> <span style="color:var(--chat-muted)">${preview}</span></span></label>`;
      }).join('');
      listEl.querySelectorAll('input[type=checkbox]').forEach(c => { c.onchange = updateCount; });
      box.querySelector('#mp-all').onchange = (e) => { listEl.querySelectorAll('input[type=checkbox]').forEach(c => { c.checked = e.target.checked; }); updateCount(); };

      box.querySelector('#mp-go').onclick = async () => {
        const indices = [...listEl.querySelectorAll('input[type=checkbox]:checked')].map(c => parseInt(c.dataset.i, 10));
        if (!indices.length) { msgEl.style.color = 'var(--chat-danger)'; msgEl.textContent = tt('selectAtLeastOneMessage'); return; }
        const password = box.querySelector('#mp-pw').value.trim();
        const hrs = parseInt(box.querySelector('#mp-exp').value, 10);
        const body = { indices }; if (password) body.password = password; if (hrs > 0) body.expiresAt = Date.now() + hrs * 3600 * 1000;
        if (baseSel.value) body.publicBaseUrl = baseSel.value;
        try {
          const d = await chatApi.json(withToken(`/api/sessions/${encodeURIComponent(getSessionName())}/share-messages`), { method: 'POST', json: body });
          navigator.clipboard?.writeText(d.url);
          msgEl.style.color = 'var(--chat-success)'; msgEl.textContent = tt('generatedAndCopied', { url: d.url });
        } catch (e) { msgEl.style.color = 'var(--chat-danger)'; msgEl.textContent = chatApi.errorText(e); }
      };
    }

    async function openShareDialog() {
      const overlay = document.createElement('div');
      overlay.style.cssText = 'position:fixed;inset:0;background:var(--chat-overlay);z-index:10000;display:flex;align-items:center;justify-content:center;padding:16px;';
      const box = document.createElement('div');
      box.style.cssText = 'background:var(--chat-surface);border:1px solid var(--chat-line);border-radius:12px;padding:18px;width:560px;max-width:94vw;max-height:90vh;overflow:auto;color:var(--chat-text);';
      const extraButtons = typeof handoffButtonsHtml === 'function' ? handoffButtonsHtml(SHARE_MODE_BUTTON_STYLE) : '';
      box.innerHTML = `
        <div style="font-size:15px;font-weight:600;margin-bottom:4px;">${tt('shareSession')}</div>
        <div style="font-size:12px;color:var(--chat-muted);line-height:1.6;margin-bottom:10px;">${tt('shareDesc')} <b style="color:var(--chat-warning);">${tt('shareOperateWarn')}</b></div>
        <div style="display:flex;gap:8px;flex-wrap:wrap;margin-bottom:12px;"><button id="sh-msgmode" style="${SHARE_MODE_BUTTON_STYLE}">✂️ ${tt('shareSelectedMessages')}</button>${extraButtons}</div>
        <div style="display:flex;gap:8px;align-items:center;margin-bottom:4px;">
          <span style="font-size:12px;color:var(--chat-muted);flex:none;">链接根域</span>
          <select id="sh-base" disabled data-hint-id="sh-base-hint" style="${SHARE_BASE_SELECT_STYLE}"><option>读取可用地址…</option></select>
        </div>
        <div id="sh-base-hint" style="font-size:12px;color:var(--chat-warning);min-height:16px;margin-bottom:8px;"></div>
        <div style="display:flex;gap:8px;flex-wrap:wrap;align-items:center;margin-bottom:10px;">
          <select id="sh-access" style="background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:13px;padding:7px 9px;">
            <option value="view">${tt('shareViewOnly')}</option>
            <option value="operate">${tt('shareOperate')}</option>
          </select>
          <input id="sh-pw" placeholder="${tt('sharePassword')}" style="flex:1;min-width:160px;background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:13px;padding:7px 9px;">
          <select id="sh-exp" style="background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:13px;padding:7px 9px;">
            <option value="0">${tt('neverExpires')}</option><option value="1">${tt('oneHour')}</option><option value="24">${tt('oneDay')}</option><option value="168">${tt('sevenDays')}</option>
          </select>
          <button id="sh-create" style="background:#238636;border:1px solid #2ea043;border-radius:6px;color:#fff;font-size:13px;padding:7px 14px;cursor:pointer;">${tt('shareGenerate')}</button>
        </div>
        <div id="sh-msg" style="font-size:12px;min-height:16px;margin-bottom:8px;"></div>
        <div style="font-size:12px;color:var(--chat-muted);margin-bottom:6px;">${tt('existingShares')}</div>
        <div id="sh-list"><div style="color:var(--chat-muted);font-size:12px;">${tt('loading')}</div></div>
        <div style="display:flex;justify-content:flex-end;margin-top:12px;"><button id="sh-close" style="background:var(--chat-soft);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:13px;padding:6px 14px;cursor:pointer;">${tt('close')}</button></div>`;
      overlay.appendChild(box); document.body.appendChild(overlay);
      const close = () => overlay.remove();
      box.querySelector('#sh-close').onclick = close;
      box.querySelector('#sh-msgmode').onclick = () => { close(); openMessagePicker(); };
      const exportBtn = box.querySelector('#sh-handoff');
      if (exportBtn) exportBtn.onclick = () => { close(); openHandoffExport?.(); };
      const importBtn = box.querySelector('#sh-handoff-in');
      if (importBtn) importBtn.onclick = () => { close(); openHandoffImport?.(); };
      overlay.onclick = (e) => { if (e.target === overlay) close(); };
      const msg = box.querySelector('#sh-msg');
      const listEl = box.querySelector('#sh-list');
      const baseSel = box.querySelector('#sh-base');
      multiccMountBaseUrlSelect(baseSel);

      async function refresh() {
        try { const d = await shareApi('GET', '/shares'); listEl.innerHTML = d.shares.length ? d.shares.map(shareRow).join('') : `<div style="color:var(--chat-muted);font-size:12px;">${tt('none')}</div>`; }
        catch (e) { listEl.innerHTML = `<div style="color:var(--chat-danger);font-size:12px;">${escapeHtml(chatApi.errorText(e))}</div>`; }
      }
      listEl.addEventListener('click', async (e) => {
        const btn = e.target.closest('button');
        if (!btn) return;
        if (btn.hasAttribute('data-copy')) {
          navigator.clipboard?.writeText(btn.dataset.copy);
          btn.textContent = tt('shareCopied');
          setTimeout(() => { if (btn.isConnected) btn.textContent = tt('copy'); }, 1200);
        } else if (btn.hasAttribute('data-del')) {
          if (!(await chatLiveUi.confirm(tt('revokeShareConfirm'), { danger: true }))) return;
          const token = btn.dataset.del;
          if (!token) return;
          btn.disabled = true;
          btn.textContent = tt('revoking');
          shareApi('DELETE', '/share/' + encodeURIComponent(token))
            .then(() => refresh())
            .catch(err => chatLiveUi.alert(chatApi.errorText(err)))
            .finally(() => { if (btn.isConnected) { btn.disabled = false; btn.textContent = tt('revoke'); } });
        }
      });
      box.querySelector('#sh-create').onclick = async () => {
        const access = box.querySelector('#sh-access').value;
        const password = box.querySelector('#sh-pw').value.trim();
        const hrs = parseInt(box.querySelector('#sh-exp').value, 10);
        if (access === 'operate' && !password) { msg.textContent = tt('sharePasswordRequired'); msg.style.color = 'var(--chat-danger)'; return; }
        const body = { access };
        if (password) body.password = password;
        if (hrs > 0) body.expiresAt = Date.now() + hrs * 3600 * 1000;
        if (baseSel.value) body.publicBaseUrl = baseSel.value;
        try {
          const d = await shareApi('POST', '/share', body);
          msg.style.color = 'var(--chat-success)'; msg.textContent = tt('generatedLink', { url: d.url });
          navigator.clipboard?.writeText(d.url);
          box.querySelector('#sh-pw').value = '';
          refresh();
        } catch (e) { msg.style.color = 'var(--chat-danger)'; msg.textContent = chatApi.errorText(e); }
      };
      refresh();
    }

    function bindCwdModal({ getCwd, onConfirmCwd }) {
      const cwdModal = document.getElementById('cwd-modal');
      const cwdInput = document.getElementById('cwd-input');
      const cwdError = document.getElementById('cwd-error');
      const cwdConfirm = document.getElementById('cwd-modal-confirm');
      const cwdCancel = document.getElementById('cwd-modal-cancel');
      const cwdChange = document.getElementById('cwd-change');
      if (!cwdModal || !cwdInput || !cwdError || !cwdConfirm || !cwdCancel || !cwdChange) return;
      cwdChange.onclick = () => {
        cwdInput.value = getCwd();
        cwdError.style.display = 'none';
        cwdModal.classList.add('open');
        cwdInput.focus();
        cwdInput.select();
      };
      cwdCancel.onclick = () => cwdModal.classList.remove('open');
      cwdModal.onclick = (e) => { if (e.target === cwdModal) cwdModal.classList.remove('open'); };
      cwdInput.onkeydown = (e) => {
        if (e.key === 'Enter') cwdConfirm.click();
        if (e.key === 'Escape') cwdCancel.click();
      };
      cwdConfirm.onclick = () => {
        const newCwd = cwdInput.value.trim();
        if (!newCwd) { cwdError.textContent = 'Path required'; cwdError.style.display = 'block'; return; }
        cwdModal.classList.remove('open');
        onConfirmCwd(newCwd);
      };
    }

    return {
      bindCwdModal,
      memoryToText,
      openMemoryEditor,
      openMessagePicker,
      openShareDialog,
      showRolePromptEditor,
    };
  }

  root.MultiCCChatModals = { create, memoryToText };
})(window);
