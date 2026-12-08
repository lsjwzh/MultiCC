'use strict';

// Unified attachment preview modal (<dialog>.showModal so it stacks above other
// top-layer dialogs like Air's #quick-task-dialog) + shared Air quick-task
// attachment chip uploader/renderer.
(function attachAttachmentPreview(root, factory) {
  const api = factory(root);
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.MultiCCAttachmentPreview = api;
})(typeof window !== 'undefined' ? window : globalThis, function createApi(root) {
  const MAX_TEXT_PREVIEW_BYTES = 200 * 1024;
  let activeDialog = null;

  function mediaApi() {
    return (root && root.MultiCCUserMessageMedia)
      || (typeof require === 'function' ? require('./user-message-media.js') : null);
  }

  function translate(key, params, fallback) {
    try {
      if (root && typeof root.t === 'function') {
        const res = root.t(key, params);
        if (res && res !== key) return res;
      }
    } catch (_) {}
    if (!fallback) return key;
    return params
      ? String(fallback).replace(/\{(\w+)\}/g, (m, k) => (params[k] != null ? String(params[k]) : m))
      : String(fallback);
  }

  function formatBytes(bytes) {
    const n = Number(bytes);
    if (!Number.isFinite(n) || n < 0) return '';
    if (n < 1024) return `${n} B`;
    if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
    return `${(n / (1024 * 1024)).toFixed(2)} MB`;
  }

  function resolveInlineUrl(item, opts) {
    if (item.url) return item.url;
    const m = mediaApi();
    if (item.path && m && typeof m.buildDownloadUrl === 'function') {
      return m.buildDownloadUrl(item.path, {
        inline: true,
        withToken: opts.withToken || (root && root.withToken),
        machineScope: opts.machineScope || (root && root.MultiCCMachineScope),
      });
    }
    return '';
  }

  function resolveDownloadUrl(item, opts) {
    const m = mediaApi();
    if (item.path && m && typeof m.buildDownloadUrl === 'function') {
      return m.buildDownloadUrl(item.path, {
        inline: false,
        withToken: opts.withToken || (root && root.withToken),
        machineScope: opts.machineScope || (root && root.MultiCCMachineScope),
      });
    }
    return item.url || '';
  }

  function close() {
    if (!activeDialog) return;
    const dlg = activeDialog;
    activeDialog = null;
    try {
      if (dlg.open && typeof dlg.close === 'function') dlg.close();
      else dlg.remove();
    } catch (_) {
      try { dlg.remove(); } catch (_err) {}
    }
  }

  async function readTextPreview(item, inlineUrl, fetchFn) {
    if (item.file && (typeof item.file.text === 'function' || typeof item.file.slice === 'function')) {
      const truncated = Number(item.file.size) > MAX_TEXT_PREVIEW_BYTES;
      const slice = truncated && typeof item.file.slice === 'function'
        ? item.file.slice(0, MAX_TEXT_PREVIEW_BYTES)
        : (typeof item.file.text === 'function' ? item.file : item.file.slice(0, MAX_TEXT_PREVIEW_BYTES));
      const text = typeof slice.text === 'function'
        ? await slice.text()
        : await new Promise((resolve, reject) => {
          const reader = new (root.FileReader || FileReader)();
          reader.onload = () => resolve(String(reader.result || ''));
          reader.onerror = () => reject(reader.error || new Error('read failed'));
          reader.readAsText(slice);
        });
      return { text, truncated };
    }
    if (!inlineUrl || typeof fetchFn !== 'function') {
      throw new Error('No preview source');
    }
    const resp = await fetchFn(inlineUrl, { credentials: 'same-origin' });
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    const full = await resp.text();
    if (full.length > MAX_TEXT_PREVIEW_BYTES) {
      return { text: full.slice(0, MAX_TEXT_PREVIEW_BYTES), truncated: true };
    }
    return { text: full, truncated: false };
  }

  function open(item, options) {
    const opts = options || {};
    const doc = opts.document || (root && root.document);
    if (!doc || !doc.body || !item) return null;
    close();

    const m = mediaApi();
    const name = String(item.name || (item.file && item.file.name) || (m ? m.basenameOf(item.path) : item.path) || 'file');
    const mime = String(item.mime || (item.file && item.file.type) || '');
    const size = item.size != null ? item.size : (item.file && item.file.size);
    const kind = item.kind || (m ? m.classifyAttachmentKind(name || item.path, mime) : 'file');
    const icon = m ? m.fileIconFor(name || item.path, mime) : '📎';
    const inlineUrl = resolveInlineUrl(item, opts);
    const downloadUrl = resolveDownloadUrl(item, opts);
    const fetchFn = opts.fetch || (root && typeof root.fetch === 'function' ? root.fetch.bind(root) : null);

    let ephemeralObjectUrl = '';
    const effectiveInlineUrl = (() => {
      if (inlineUrl) return inlineUrl;
      if (item.file && root && root.URL && typeof root.URL.createObjectURL === 'function') {
        ephemeralObjectUrl = root.URL.createObjectURL(item.file);
        return ephemeralObjectUrl;
      }
      return '';
    })();

    const dialog = doc.createElement('dialog');
    dialog.className = 'mc-attach-preview-dialog';
    dialog.setAttribute('aria-label', name);

    const head = doc.createElement('div');
    head.className = 'mc-ap-head';
    const titleWrap = doc.createElement('div');
    titleWrap.className = 'mc-ap-title-wrap';
    const iconEl = doc.createElement('span');
    iconEl.className = 'mc-ap-icon';
    iconEl.textContent = icon;
    const titleEl = doc.createElement('span');
    titleEl.className = 'mc-ap-title';
    titleEl.textContent = name;
    titleEl.title = name;
    titleWrap.appendChild(iconEl);
    titleWrap.appendChild(titleEl);
    const metaParts = [];
    if (size != null && formatBytes(size)) metaParts.push(formatBytes(size));
    if (mime) metaParts.push(mime);
    if (metaParts.length) {
      const metaEl = doc.createElement('span');
      metaEl.className = 'mc-ap-meta';
      metaEl.textContent = metaParts.join(' · ');
      titleWrap.appendChild(metaEl);
    }
    const closeBtn = doc.createElement('button');
    closeBtn.type = 'button';
    closeBtn.className = 'mc-ap-close';
    closeBtn.setAttribute('aria-label', translate('close', null, '关闭'));
    closeBtn.textContent = '×';
    closeBtn.onclick = () => close();
    head.appendChild(titleWrap);
    head.appendChild(closeBtn);

    const body = doc.createElement('div');
    body.className = 'mc-ap-body';

    function renderFallbackCard(noteText) {
      body.classList.remove('is-text', 'is-pdf');
      body.replaceChildren();
      const card = doc.createElement('div');
      card.className = 'mc-ap-file-card';
      const cIcon = doc.createElement('div');
      cIcon.className = 'mc-ap-file-card-icon';
      cIcon.textContent = icon;
      const cName = doc.createElement('div');
      cName.className = 'mc-ap-file-card-name';
      cName.textContent = name;
      card.appendChild(cIcon);
      card.appendChild(cName);
      if (metaParts.length) {
        const cMeta = doc.createElement('div');
        cMeta.className = 'mc-ap-note';
        cMeta.textContent = metaParts.join(' · ');
        card.appendChild(cMeta);
      }
      if (noteText) {
        const cNote = doc.createElement('div');
        cNote.className = 'mc-ap-note';
        cNote.textContent = noteText;
        card.appendChild(cNote);
      }
      if (item.path) {
        const cPath = doc.createElement('div');
        cPath.className = 'mc-ap-file-card-path';
        cPath.textContent = item.path;
        card.appendChild(cPath);
      }
      body.appendChild(card);
    }

    if (kind === 'image' && effectiveInlineUrl) {
      const img = doc.createElement('img');
      img.className = 'mc-ap-img';
      img.src = effectiveInlineUrl;
      img.alt = name;
      img.addEventListener('error', () => {
        renderFallbackCard(translate('attachPreviewLoadFailed', null, '无法加载图片预览'));
      });
      body.appendChild(img);
    } else if (kind === 'video' && effectiveInlineUrl) {
      const video = doc.createElement('video');
      video.className = 'mc-ap-video';
      video.controls = true;
      video.playsInline = true;
      video.src = effectiveInlineUrl;
      video.addEventListener('error', () => {
        renderFallbackCard(translate('attachPreviewLoadFailed', null, '浏览器不支持预览此视频格式，可下载查看'));
      });
      body.appendChild(video);
    } else if (kind === 'audio' && effectiveInlineUrl) {
      const wrap = doc.createElement('div');
      wrap.className = 'mc-ap-audio-wrap';
      const aIcon = doc.createElement('div');
      aIcon.className = 'mc-ap-file-card-icon';
      aIcon.textContent = '🎵';
      const audio = doc.createElement('audio');
      audio.className = 'mc-ap-audio';
      audio.controls = true;
      audio.src = effectiveInlineUrl;
      wrap.appendChild(aIcon);
      wrap.appendChild(audio);
      body.appendChild(wrap);
    } else if (kind === 'pdf' && effectiveInlineUrl) {
      body.classList.add('is-pdf');
      const frame = doc.createElement('iframe');
      frame.className = 'mc-ap-pdf';
      frame.src = effectiveInlineUrl;
      frame.title = name;
      body.appendChild(frame);
    } else if (kind === 'text' && (item.file || effectiveInlineUrl)) {
      body.classList.add('is-text');
      const wrap = doc.createElement('div');
      wrap.className = 'mc-ap-text-wrap';
      const pre = doc.createElement('pre');
      pre.className = 'mc-ap-text';
      pre.textContent = translate('loading', null, '加载中…');
      wrap.appendChild(pre);
      body.appendChild(wrap);
      readTextPreview(item, effectiveInlineUrl, fetchFn).then(({ text, truncated }) => {
        if (!dialog.isConnected) return;
        pre.textContent = text || translate('attachPreviewEmptyFile', null, '（空文件）');
        if (truncated) {
          const note = doc.createElement('div');
          note.className = 'mc-ap-note';
          note.textContent = translate('attachPreviewTruncated', null, '文件较大，仅展示前 200 KB 内容');
          wrap.appendChild(note);
        }
      }).catch(() => {
        if (!dialog.isConnected) return;
        renderFallbackCard(translate('attachPreviewLoadFailed', null, '无法读取文本预览'));
      });
    } else {
      renderFallbackCard(translate('attachPreviewUnsupported', null, '此文件类型不支持页内直接渲染，可下载或打开查看'));
    }

    const foot = doc.createElement('div');
    foot.className = 'mc-ap-foot';
    if (item.path) {
      const pathEl = doc.createElement('span');
      pathEl.className = 'mc-ap-foot-path';
      pathEl.textContent = item.path;
      pathEl.title = item.path;
      foot.appendChild(pathEl);
    }
    const actions = doc.createElement('div');
    actions.className = 'mc-ap-actions';

    if (typeof item.onRemove === 'function') {
      const rmBtn = doc.createElement('button');
      rmBtn.type = 'button';
      rmBtn.className = 'mc-ap-btn is-danger';
      rmBtn.textContent = translate('attachPreviewRemove', null, '移除附件');
      rmBtn.onclick = () => {
        close();
        try { item.onRemove(); } catch (_) {}
      };
      actions.appendChild(rmBtn);
    }

    if (effectiveInlineUrl && (kind === 'image' || kind === 'pdf' || kind === 'video' || kind === 'audio')) {
      const openLink = doc.createElement('a');
      openLink.className = 'mc-ap-btn';
      openLink.href = effectiveInlineUrl;
      openLink.target = '_blank';
      openLink.rel = 'noopener';
      openLink.textContent = translate('attachPreviewOpenTab', null, '新标签打开');
      actions.appendChild(openLink);
    }

    if (downloadUrl) {
      const dlLink = doc.createElement('a');
      dlLink.className = 'mc-ap-btn is-primary';
      dlLink.href = downloadUrl;
      dlLink.download = name;
      dlLink.textContent = translate('download', null, '下载');
      actions.appendChild(dlLink);
    }

    foot.appendChild(actions);
    dialog.appendChild(head);
    dialog.appendChild(body);
    dialog.appendChild(foot);

    dialog.addEventListener('click', event => {
      if (event.target === dialog) close();
    });
    dialog.addEventListener('close', () => {
      if (ephemeralObjectUrl && root && root.URL && typeof root.URL.revokeObjectURL === 'function') {
        try { root.URL.revokeObjectURL(ephemeralObjectUrl); } catch (_) {}
        ephemeralObjectUrl = '';
      }
      dialog.remove();
      if (activeDialog === dialog) activeDialog = null;
    });

    doc.body.appendChild(dialog);
    activeDialog = dialog;
    if (typeof dialog.showModal === 'function') dialog.showModal();
    else dialog.setAttribute('open', '');
    return dialog;
  }

  // Cleanup any blob object URLs stored on quick-task file chips.
  function clearContainer(container) {
    if (!container) return;
    const chips = typeof container.querySelectorAll === 'function'
      ? Array.from(container.querySelectorAll('[data-preview-url]'))
      : [];
    for (const chip of chips) {
      const url = chip.dataset && chip.dataset.previewUrl;
      if (url && root && root.URL && typeof root.URL.revokeObjectURL === 'function') {
        try { root.URL.revokeObjectURL(url); } catch (_) {}
      }
    }
    if (typeof container.replaceChildren === 'function') container.replaceChildren();
    else container.innerHTML = '';
  }

  // Shared uploader & thumbnail/preview chip renderer for Air's #quick-task-form
  // (mounted both on the directory home page and inside the "+ 新任务" dialog).
  async function uploadQuickTaskFiles(files, options) {
    const opts = options || {};
    const doc = opts.document || (root && root.document);
    const container = opts.container || (doc && doc.getElementById('quick-task-files'));
    const attachBtn = opts.attachButton || (doc && doc.getElementById('quick-task-attach'));
    const fileInput = opts.fileInput || (doc && doc.getElementById('quick-task-file-input'));
    const fetchFn = opts.fetch || (root && typeof root.fetch === 'function' ? root.fetch.bind(root) : null);
    const tFn = opts.t || ((key, params) => translate(key, params));
    const isEnabled = typeof opts.isAttachEnabled === 'function' ? opts.isAttachEnabled : () => true;
    const uploadUrl = typeof opts.uploadUrl === 'function' ? opts.uploadUrl() : (opts.uploadUrl || '/api/upload');
    const m = mediaApi();
    if (!doc || !container || !fetchFn) return;

    if (attachBtn) attachBtn.disabled = true;
    for (const file of Array.from(files || [])) {
      const fileName = file.name || 'pasted-file';
      const isImage = m ? m.isImageAttachmentPath(fileName, file.type) : (file.type || '').startsWith('image/');
      const chip = doc.createElement('span');
      chip.className = 'quick-task-file is-uploading is-previewable' + (isImage ? ' is-image' : '');
      chip.title = translate('attachClickToPreview', null, '点击预览');

      let previewUrl = '';
      if (isImage && root && root.URL && typeof root.URL.createObjectURL === 'function') {
        previewUrl = root.URL.createObjectURL(file);
        chip.dataset.previewUrl = previewUrl;
        const img = doc.createElement('img');
        img.className = 'quick-task-file-thumb';
        img.src = previewUrl;
        img.alt = fileName;
        chip.appendChild(img);
      } else {
        const iconEl = doc.createElement('span');
        iconEl.className = 'quick-task-file-icon';
        iconEl.textContent = m ? m.fileIconFor(fileName, file.type) : '📎';
        chip.appendChild(iconEl);
      }

      const nameEl = doc.createElement('span');
      nameEl.className = 'quick-task-file-name';
      nameEl.textContent = tFn('airQuickUploading', { name: fileName });
      chip.appendChild(nameEl);

      const removeChip = () => {
        if (previewUrl && root && root.URL && typeof root.URL.revokeObjectURL === 'function') {
          try { root.URL.revokeObjectURL(previewUrl); } catch (_) {}
          previewUrl = '';
        }
        chip.remove();
      };

      const removeBtn = doc.createElement('button');
      removeBtn.type = 'button';
      removeBtn.className = 'quick-task-file-remove';
      removeBtn.textContent = '×';
      removeBtn.setAttribute('aria-label', tFn('airQuickRemoveFile', { name: fileName }));
      removeBtn.onclick = event => {
        event.stopPropagation();
        removeChip();
      };
      chip.appendChild(removeBtn);

      chip.onclick = event => {
        if (event && event.target === removeBtn) return;
        open({
          file,
          name: fileName,
          mime: file.type || '',
          size: file.size,
          path: chip.dataset.path || '',
          url: previewUrl || '',
          onRemove: removeChip,
        }, { document: doc, fetch: fetchFn });
      };

      container.appendChild(chip);

      try {
        const form = new (opts.FormData || root.FormData || FormData)();
        form.append('file', file, fileName);
        const response = await fetchFn(uploadUrl, { method: 'POST', body: form });
        const result = await response.json();
        if (!response.ok || !result.path) throw new Error(result.error || `HTTP ${response.status}`);
        chip.dataset.path = result.path;
        chip.classList.remove('is-uploading');
        nameEl.textContent = fileName;
      } catch (error) {
        chip.classList.remove('is-uploading');
        chip.classList.add('error');
        nameEl.textContent = `${fileName} · ${error.message}`;
      }
    }
    if (fileInput) fileInput.value = '';
    if (attachBtn) attachBtn.disabled = !isEnabled();
  }

  return Object.freeze({
    open,
    close,
    clearContainer,
    uploadQuickTaskFiles,
    formatBytes,
  });
});
