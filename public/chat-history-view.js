'use strict';

// DOM adapter for classic chat history. The state machine remains in
// chat-history-store.js; this module is the only owner of persisted-message
// hydration, upsert, tool-card DOM and the live assistant Markdown surface.
(function attachChatHistoryView(root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.MultiCCChatHistoryView = api;
})(typeof window !== 'undefined' ? window : globalThis, function createApi() {
  // 数字格式的唯一来源（shared/format.js，页面里先于本文件加载）。Node 侧的沙箱里
  // 没有页面全局，也没有 require，所以三种取法都留着 —— 测试要么注入
  // MultiCCFormat，要么让它落到 require 上。
  const FMT = (typeof window !== 'undefined' && window.MultiCCFormat)
    || (typeof globalThis !== 'undefined' && globalThis.MultiCCFormat)
    || (typeof require === 'function' ? require('./shared/format.js') : null);
  const TURN_PROGRESS = (typeof window !== 'undefined' && window.MultiCCChatTurnProgress)
    || (typeof globalThis !== 'undefined' && globalThis.MultiCCChatTurnProgress)
    || (typeof require === 'function' ? require('./chat-turn-progress.js') : null);
  const USER_MEDIA = (typeof window !== 'undefined' && window.MultiCCUserMessageMedia)
    || (typeof globalThis !== 'undefined' && globalThis.MultiCCUserMessageMedia)
    || (typeof require === 'function' ? require('./shared/user-message-media.js') : null);
  const TOOL_ICONS = Object.freeze({
    Bash: '>', run_command: '>',
    Read: '📄', read_file: '📄',
    Edit: '✎', edit_file: '✎',
    Write: '💾', write_file: '💾',
    Glob: '🔍', find_by_name: '🔍',
    Grep: '🔎', grep_search: '🔎',
    WebFetch: '🌐', WebSearch: '🌐', search_web: '🌐',
    Agent: '🤖', Task: '🤖', invoke_subagent: '🤖',
    update_steps: '☑', TodoWrite: '☑', todowrite: '☑', update_plan: '☑',
    TaskCreate: '☑', TaskUpdate: '☑',
  });
  const STEP_LIST_TOOL_KEYS = new Set([
    'update_steps', 'todowrite', 'todo_write', 'update_plan', 'todo_list',
  ]);
  const STEP_STATUS_ICONS = Object.freeze({
    done: '✓',
    in_progress: '▶',
    failed: '✕',
    skipped: '–',
    pending: '○',
  });

  function canonicalToolKey(name) {
    const raw = asText(name).trim();
    if (!raw) return '';
    const parts = raw.split('__');
    const base = (raw.startsWith('mcp__') && parts.length >= 3)
      ? parts.slice(2).join('__')
      : raw;
    return base.toLowerCase();
  }

  function isStepListToolName(name) {
    return STEP_LIST_TOOL_KEYS.has(canonicalToolKey(name));
  }

  function isTaskStepToolName(name) {
    const k = canonicalToolKey(name);
    return k === 'taskcreate' || k === 'taskupdate';
  }

  function isStepToolName(name) {
    return isStepListToolName(name) || isTaskStepToolName(name);
  }

  function asText(value) {
    if (typeof value === 'string') return value;
    if (value == null) return '';
    try { return JSON.stringify(value); } catch (_) { return String(value); }
  }

  // System-injected messages (src/session/delivery.js SYSTEM_PREFIX) are stored
  // as role=user rows, but nobody typed them: the engine writes them. Same
  // token the server matches on — one constant, one recognition rule.
  const SYSTEM_INJECT_PREFIX = '🔇';

  // Split an injected message into "title + body". The engine labels most of
  // them with a leading 【…】 bracket (后台任务完成 ×2, 延迟条件已到, 内置任务已中断…)
  // and that label is the title; the rest is the body. Two injections ship
  // label-less on a single line (autoContinue's 「继续：…」, bgCheck's
  // 「[后台进程检查] …」) — that line becomes the title and the body stays empty,
  // so the renderer draws no expand control it has nothing to expand.
  // Returns null for anything that is not an injected message.
  function parseSystemInject(value) {
    const raw = asText(value).trimStart();
    if (!raw.startsWith(SYSTEM_INJECT_PREFIX)) return null;
    const rest = raw.slice(SYSTEM_INJECT_PREFIX.length).trim();
    if (!rest) return null; // a bare prefix has nothing worth drawing
    const labelled = /^【([^】\n]+)】[ \t]*\n?/.exec(rest);
    if (labelled) {
      return Object.freeze({ label: labelled[1].trim(), body: rest.slice(labelled[0].length).trim() });
    }
    const lineBreak = rest.indexOf('\n');
    if (lineBreak < 0) return Object.freeze({ label: rest, body: '' });
    return Object.freeze({ label: rest.slice(0, lineBreak).trim(), body: rest.slice(lineBreak + 1).trim() });
  }

  // 无人值守（docs/unattended-mode.md）插进对话的每条消息都带同一个中英双语
  // 标记：🔇[无人值守 Unattended] <instruction>。标记由内核统一加（客户端只读），
  // 所以历史回放和实时广播用同一个字面量识别。返回 null 表示不是无人值守消息；
  // 否则给出剥掉 🔇 与标记之后的正文，供“🤖 无人值守”小卡片/轨迹行渲染。
  const UNATTENDED_MARKER = '[无人值守 Unattended]';
  function parseUnattendedMarker(value) {
    let rest = asText(value).trimStart();
    if (rest.startsWith(SYSTEM_INJECT_PREFIX)) rest = rest.slice(SYSTEM_INJECT_PREFIX.length).trimStart();
    if (!rest.startsWith(UNATTENDED_MARKER)) return null;
    return Object.freeze({ text: rest.slice(UNATTENDED_MARKER.length).trim() });
  }
  function stripUnattendedMarker(value) {
    const parsed = parseUnattendedMarker(value);
    return parsed ? parsed.text : asText(value).trim();
  }
  // 持久化的 UI-only 轨迹行（kind 'unattended_trace'）不是任何一方的发言，
  // 渲染成居中的静音行。两种命名都认，等后端定稿后只会剩下一种。
  function isUnattendedTrace(message) {
    return !!message && (message.kind === 'unattended_trace' || message.traceKind === 'unattended_trace');
  }

  // Render a wall-clock span as the short suffix shown after "done"/"failed".
  // Mirrors DSH's measured-state tag — the real elapsed time of a tool call,
  // never a fabricated 0ms. The rules live in shared/format.js (the one span
  // formatter); this name is kept because every caller here reads it as
  // "how long did that tool take".
  function humanizeDuration(ms) {
    return FMT.formatDuration(ms);
  }

  function normalizeStepStatus(raw, completedBool) {
    const s = asText(raw).trim().toLowerCase();
    if (s === 'done' || s === 'completed') return 'done';
    if (s === 'in_progress' || s === 'inprogress' || s === 'running' || s === 'active') return 'in_progress';
    if (s === 'failed' || s === 'error') return 'failed';
    if (s === 'skipped' || s === 'cancelled' || s === 'canceled') return 'skipped';
    if (!s && completedBool === true) return 'done';
    return 'pending';
  }

  function normalizeStepItems(parsed) {
    const p = parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : null;
    if (!p) return null;
    const raw = Array.isArray(p.steps) ? p.steps
      : Array.isArray(p.todos) ? p.todos
      : Array.isArray(p.plan) ? p.plan
      : Array.isArray(p.items) ? p.items
      : null;
    if (!raw || !raw.length) return null;
    const items = [];
    for (const item of raw) {
      if (!item || typeof item !== 'object') continue;
      const status = normalizeStepStatus(item.status, item.completed);
      const title = asText(
        (status === 'in_progress' && item.activeForm)
          ? item.activeForm
          : (item.title || item.content || item.step || item.text || item.subject || item.activeForm || '')
      ).replace(/\s+/g, ' ').trim();
      if (!title) continue;
      items.push({ title, status });
    }
    return items.length ? items : null;
  }

  function parseCreatedTaskId(rawResult, fallbackSeq) {
    const text = asText(rawResult).trim();
    if (text) {
      const m = /Task\s*#\s*([A-Za-z0-9_-]+)/i.exec(text);
      if (m && m[1]) return m[1];
      if (text.startsWith('{')) {
        try {
          const obj = JSON.parse(text);
          const id = obj?.task?.id ?? obj?.id ?? obj?.taskId;
          if (id != null && String(id).trim()) return String(id).trim();
        } catch (_) {}
      }
    }
    return String(fallbackSeq);
  }

  function parseToolInputObject(tool) {
    if (!tool || typeof tool !== 'object') return null;
    if (tool.input && typeof tool.input === 'object' && !Array.isArray(tool.input)) return tool.input;
    if (typeof tool.inputJson === 'string' && tool.inputJson.trim()) {
      try {
        const parsed = JSON.parse(tool.inputJson);
        return (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) ? parsed : null;
      } catch (_) {
        return null;
      }
    }
    return null;
  }

  function extractLatestStepsFromTools(tools) {
    if (!Array.isArray(tools) || !tools.length) return null;
    let latestListSteps = null;
    let lastListIdx = -1;
    const taskMap = new Map();
    let lastTaskIdx = -1;
    let nextSeq = 1;
    for (let i = 0; i < tools.length; i += 1) {
      const tool = tools[i];
      if (!tool) continue;
      const key = canonicalToolKey(tool.name);
      if (!key) continue;
      const input = parseToolInputObject(tool);
      if (!input) continue;
      if (STEP_LIST_TOOL_KEYS.has(key)) {
        const steps = normalizeStepItems(input);
        if (steps) {
          latestListSteps = steps;
          lastListIdx = i;
        }
      } else if (key === 'taskcreate') {
        const seq = nextSeq++;
        const id = parseCreatedTaskId(tool.result !== undefined ? tool.result : tool.resultText, seq);
        const subject = asText(input.subject || input.title || input.content || '').replace(/\s+/g, ' ').trim();
        const activeForm = asText(input.activeForm || '').replace(/\s+/g, ' ').trim();
        const status = normalizeStepStatus(input.status, input.completed);
        if (subject || activeForm) {
          taskMap.set(id, { subject, activeForm, status });
          lastTaskIdx = i;
        }
      } else if (key === 'taskupdate') {
        const id = asText(input.taskId != null ? input.taskId : input.id).trim();
        if (!id) continue;
        const rawStatus = asText(input.status || '').trim().toLowerCase();
        if (rawStatus === 'deleted' || rawStatus === 'removed') {
          if (taskMap.delete(id)) lastTaskIdx = i;
          continue;
        }
        const existing = taskMap.get(id);
        const subject = asText(
          input.subject || input.title || input.content || (existing ? existing.subject : '')
        ).replace(/\s+/g, ' ').trim();
        const activeForm = asText(
          input.activeForm != null ? input.activeForm : (existing ? existing.activeForm : '')
        ).replace(/\s+/g, ' ').trim();
        const status = rawStatus
          ? normalizeStepStatus(rawStatus, input.completed)
          : (existing ? existing.status : 'pending');
        if (subject || activeForm) {
          taskMap.set(id, { subject, activeForm, status });
          lastTaskIdx = i;
        }
      }
    }
    if (lastListIdx >= lastTaskIdx) return latestListSteps;
    const taskSteps = [];
    for (const t of taskMap.values()) {
      const title = (t.status === 'in_progress' && t.activeForm) ? t.activeForm : (t.subject || t.activeForm);
      if (title) taskSteps.push({ title, status: t.status });
    }
    return taskSteps.length ? taskSteps : null;
  }

  function formatStepsSummary(steps) {
    if (!Array.isArray(steps) || !steps.length) return '';
    const done = steps.filter(step => step.status === 'done').length;
    const active = steps.find(step => step.status === 'in_progress');
    if (active) return `${done}/${steps.length} · ${active.title}`;
    const failed = steps.find(step => step.status === 'failed');
    if (failed) return `${done}/${steps.length} · ${failed.title}`;
    if (done === steps.length) return `${done}/${steps.length} 已完成`;
    return `${done}/${steps.length}`;
  }

  function extractToolSummary(name, parsed) {
    const p = parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : {};
    if (isStepListToolName(name)) {
      const steps = normalizeStepItems(p);
      if (steps) return formatStepsSummary(steps);
    }
    const key = canonicalToolKey(name);
    if (key === 'taskcreate') {
      return asText(p.subject || p.title || p.activeForm || p.description || '').replace(/\s+/g, ' ').trim();
    }
    if (key === 'taskupdate') {
      const id = asText(p.taskId != null ? p.taskId : p.id).trim();
      const label = asText(p.subject || p.activeForm || p.status || '').replace(/\s+/g, ' ').trim();
      if (id && label) return `#${id} · ${label}`;
      return id ? `#${id}` : label;
    }
    const pick = p.description || p.toolSummary || p.command || p.CommandLine || p.cmd
      || p.pattern || p.Query || p.query
      || p.file_path || p.path || p.Path || p.TargetFile || p.AbsolutePath
      || p.DirectoryPath || p.SearchPath
      || p.url || p.prompt || p.Prompt || p.Role || p.subject || '';
    return asText(pick).replace(/\s+/g, ' ').trim();
  }

  // Render a tool's input as a typed, human-readable preview instead of a raw
  // JSON blob (DSH ToolRow: terminal / file / diff / web / agent views). Every
  // field is coerced through asText and the result is assigned to textContent,
  // so model-generated or file content (which may carry markup) is shown as
  // text, never parsed as HTML. Unknown tool names fall back to pretty JSON.
  function renderToolInput(name, parsed) {
    const p = parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : {};
    const file = asText(p.file_path || p.path || p.Path || p.TargetFile || p.AbsolutePath || p.DirectoryPath || p.SearchPath);
    switch (name) {
      case 'Bash':
      case 'run_command':
        return '$ ' + asText(p.command || p.CommandLine || p.cmd || '');
      case 'Read':
      case 'read_file':
        return file + rangeSuffix(p);
      case 'Glob':
      case 'find_by_name':
        return asText(p.pattern || p.Pattern || '') + (file ? '\nin ' + file : '');
      case 'Grep':
      case 'grep_search':
        return '/' + asText(p.pattern || p.Query || '') + '/' + (file ? '  ' + file : '')
          + (p.include ? ' --include=' + asText(p.include) : '')
          + (p['-i'] || p.case_insensitive ? ' -i' : '');
      case 'Write':
      case 'write_file': {
        const body = p.content != null ? p.content : p.Content;
        return file + (body != null ? '\n' + asText(body) : '');
      }
      case 'Edit':
      case 'edit_file': {
        const oldStr = p.old_string != null ? p.old_string : p.Target;
        const newStr = p.new_string != null ? p.new_string : p.Replacement;
        return file + diffBlock(asText(oldStr), asText(newStr))
          + (p.replace_all ? '\n(replace all)' : '');
      }
      case 'MultiEdit': {
        const edits = Array.isArray(p.edits) ? p.edits : [];
        let out = file;
        edits.forEach((e, i) => {
          out += diffBlock(asText(e && e.old_string), asText(e && e.new_string), 'edit ' + (i + 1));
        });
        return out || '{}';
      }
      case 'WebFetch':
      case 'WebSearch':
      case 'search_web':
        return asText(p.url || p.query || p.Query || '') + (p.prompt ? '\n' + asText(p.prompt) : '');
      case 'Agent':
      case 'Task':
      case 'invoke_subagent': {
        const desc = asText(p.description || p.Role || '');
        const prompt = p.prompt != null ? p.prompt : p.Prompt;
        return desc + (prompt != null ? '\n' + asText(prompt) : '');
      }
      default: {
        if (isStepListToolName(name)) {
          const steps = normalizeStepItems(p);
          if (!steps) return JSON.stringify(parsed, null, 2);
          return steps.map(step => `[${STEP_STATUS_ICONS[step.status] || '○'}] ${step.title}`).join('\n');
        }
        const key = canonicalToolKey(name);
        if (key === 'taskcreate') {
          const subject = asText(p.subject || p.title || '').trim();
          const desc = asText(p.description || '').trim();
          if (subject || desc) return subject + (desc ? (subject ? '\n' : '') + desc : '');
        }
        if (key === 'taskupdate') {
          const id = asText(p.taskId != null ? p.taskId : p.id).trim();
          const st = asText(p.status || '').trim();
          const subject = asText(p.subject || p.activeForm || '').trim();
          if (id || st || subject) {
            return [id ? `#${id}` : '', st ? `[${st}]` : '', subject].filter(Boolean).join(' ');
          }
        }
        return JSON.stringify(parsed, null, 2);
      }
    }
  }

  function rangeSuffix(p) {
    const o = p.offset, l = p.limit;
    if (o != null || l != null) {
      return '\n(offset: ' + asText(o) + (l != null ? ', limit: ' + asText(l) : '') + ')';
    }
    const s = p.StartLine, e = p.EndLine;
    if (s == null && e == null) return '';
    if (s != null && e != null) return '\n(lines: ' + asText(s) + '-' + asText(e) + ')';
    return '\n(line: ' + asText(s != null ? s : e) + ')';
  }

  function diffBlock(oldStr, newStr, tag) {
    const t = tag ? tag + ' ' : '';
    return '\n--- ' + t + 'old\n' + oldStr + '\n+++ ' + t + 'new\n' + newStr;
  }

  function createHistoryView(options) {
    const settings = options && typeof options === 'object' ? options : {};
    const document = settings.document;
    const messagesEl = settings.messagesEl;
    if (!document || !messagesEl) throw new TypeError('document and messagesEl are required');

    const safeMarkdown = settings.safeMarkdown;
    const fixupLocalImages = typeof settings.fixupLocalImages === 'function'
      ? settings.fixupLocalImages : function noop() {};
    const fixupLocalFileLinks = typeof settings.fixupLocalFileLinks === 'function'
      ? settings.fixupLocalFileLinks : function noop() {};
    // 远控直达链接（#rs=control）的 href 修正：chat.html 的 `<base href="/">` 会把
    // 纯 fragment 解析到站点根，见 chat-remote-links.js。
    const fixupRemoteScreenLinks = typeof settings.fixupRemoteScreenLinks === 'function'
      ? settings.fixupRemoteScreenLinks : function noop() {};
    const highlightCodeBlocks = typeof settings.highlightCodeBlocks === 'function'
      ? settings.highlightCodeBlocks : function noop() {};
    const buildUsageLine = typeof settings.buildUsageLine === 'function'
      ? settings.buildUsageLine : function noUsage() { return null; };
    const buildTimingLine = typeof settings.buildTimingLine === 'function'
      ? settings.buildTimingLine : function noTiming() { return null; };
    // 模型归属：说明这条回复是哪个模型产出的。落点由 chat-live-ui 那个 attach 决定
    // （贴在时间行最右端，不额外占一行），活体与历史共用同一份实现，所以流式中的
    // 气泡和刷新后的历史落点一致。没有归属时它什么都不做。
    const attachModelAttribution = typeof settings.attachModelAttribution === 'function'
      ? settings.attachModelAttribution : function noAttribution() {};
    const attachDeleteButton = typeof settings.attachDeleteButton === 'function'
      ? settings.attachDeleteButton : function noop() {};
    const attachForkButton = typeof settings.attachForkButton === 'function'
      ? settings.attachForkButton : function noop() {};
    const attachQuoteButton = typeof settings.attachQuoteButton === 'function'
      ? settings.attachQuoteButton : function noop() {};
    const warn = typeof settings.warn === 'function' ? settings.warn : function noop() {};
    const translate = typeof settings.translate === 'function' ? settings.translate : null;
    const withToken = typeof settings.withToken === 'function' ? settings.withToken : url => url;
    const openLightbox = typeof settings.openLightbox === 'function' ? settings.openLightbox : null;
    const openAttachmentPreview = typeof settings.openAttachmentPreview === 'function' ? settings.openAttachmentPreview : null;
    const onMediaLayoutChange = typeof settings.onMediaLayoutChange === 'function' ? settings.onMediaLayoutChange : null;

    function truncate(value, limit) {
      const text = asText(value);
      return text.length > limit ? text.slice(0, limit) + '...' : text;
    }

    function directChildByClass(parent, className) {
      for (const child of Array.from(parent.children || [])) {
        if (child.classList && child.classList.contains(className)) return child;
      }
      return null;
    }

    function taskTitlePreview(value, limit = 10) {
      const characters = Array.from(asText(value).trim());
      return characters.length > limit
        ? characters.slice(0, limit).join('') + '…'
        : characters.join('');
    }

    // A deliberately quiet tail at the physical bottom of a user/assistant
    // bubble. Attribution can arrive after the turn, so this function updates
    // an existing node in place as well as creating it during history replay.
    function updateTaskTail(node) {
      if (!node?.classList || (!node.classList.contains('user') && !node.classList.contains('assistant'))) return;
      const existing = directChildByClass(node, 'msg-task-tail');
      const code = asText(node.dataset.taskShortCode).trim().toUpperCase();
      if (!/^[0-9A-Z]{4}$/.test(code)) {
        existing?.remove();
        return;
      }
      const name = asText(node.dataset.taskName).trim();
      const label = `#${code}${name ? ` · ${taskTitlePreview(name)}` : ''}`;
      const tail = existing || document.createElement('div');
      tail.className = 'msg-task-tail';
      tail.textContent = label;
      tail.title = `#${code}${name ? ` · ${name}` : ''}`;
      if (!existing) node.appendChild(tail);
    }

    // This is the sole Markdown HTML sink in the chat view. MultiCCSafeMarkdown
    // either returns DOMPurify-sanitized markup or escaped plain text. If that
    // boundary is unavailable or throws, this host writes source as textContent.
    function createMarkdownRoot(source) {
      const root = document.createElement('div');
      root.className = 'message-markdown';
      const text = asText(source);
      if (!text) return root;
      if (!safeMarkdown || typeof safeMarkdown.render !== 'function') {
        root.textContent = text;
        return root;
      }
      try {
        const safeHtml = safeMarkdown.render(text);
        root.innerHTML = typeof safeHtml === 'string' ? safeHtml : '';
        // Apply after sanitization (which strips target), including raw HTML
        // anchors. A chat embedded in Air must never navigate its own iframe.
        root.querySelectorAll('a[href]').forEach(link => {
          link.target = '_blank';
          link.rel = 'noopener noreferrer';
        });
      } catch (_) {
        root.textContent = text;
      }
      return root;
    }

    function renderMarkdownInto(contentEl, source, final) {
      const previous = directChildByClass(contentEl, 'message-markdown');
      const markdownRoot = createMarkdownRoot(source);
      if (previous) previous.replaceWith(markdownRoot);
      else contentEl.insertBefore(markdownRoot, contentEl.firstElementChild || null);
      fixupLocalImages(markdownRoot);
      fixupLocalFileLinks(markdownRoot);
      fixupRemoteScreenLinks(markdownRoot);
      if (final) highlightCodeBlocks(markdownRoot);
      return markdownRoot;
    }

    function renderCurrentText(bubble, source, options = {}) {
      if (!bubble) return null;
      const contentEl = bubble.querySelector('.msg-content');
      if (!contentEl) return null;
      renderMarkdownInto(contentEl, source, !!options.final);
      if (options.streaming && !options.final) contentEl.classList.add('streaming-dot');
      else contentEl.classList.remove('streaming-dot');
      return contentEl;
    }

    function getToolStack(contentEl) {
      let stack = directChildByClass(contentEl, 'tool-stack');
      if (!stack) {
        stack = document.createElement('details');
        stack.className = 'tool-stack';
        const summary = document.createElement('summary');
        summary.className = 'tool-stack-summary';
        stack.appendChild(summary);
        const explainApi = (typeof window !== 'undefined' && window.MultiCCChatTurnExplain)
          || (typeof globalThis !== 'undefined' && globalThis.MultiCCChatTurnExplain)
          || null;
        if (explainApi && typeof explainApi.createTriggerButton === 'function') {
          const bar = document.createElement('div');
          bar.className = 'tool-stack-explain-bar';
          const btn = explainApi.createTriggerButton(document, {
            contentEl,
            getMessageId: () => {
              const resolved = explainApi.resolveTargetFromElement?.(contentEl);
              if (resolved?.messageId) return resolved.messageId;
              let cur = contentEl;
              while (cur) {
                if (cur.dataset?.msgId) return cur.dataset.msgId;
                cur = cur.parentNode || null;
              }
              return '';
            },
          });
          if (btn) {
            bar.appendChild(btn);
            stack.appendChild(bar);
          }
        }
        contentEl.appendChild(stack);
      }
      return stack;
    }

    function updateToolSummary(stack) {
      if (!stack || !stack.classList.contains('tool-stack')) return;
      const cards = Array.from(stack.querySelectorAll('.tool-card'));
      const streamingTurn = !!(stack.parentNode && stack.parentNode.classList
        && stack.parentNode.classList.contains('streaming-dot'));
      const running = streamingTurn || cards.some(card => card.classList.contains('tool-running'));
      const failed = cards.some(card => card.dataset.toolError === '1');
      const statusKey = running ? 'workProgressRunning' : failed ? 'workProgressIssue' : 'workProgressChecked';
      const fallback = running ? 'AI 正在处理' : failed ? '处理时遇到问题' : '处理步骤已完成';
      const label = translate ? translate(statusKey) : fallback;
      const count = translate ? translate('technicalDetailsCount', { n: cards.length }) : '技术详情 · ' + cards.length;
      stack.querySelector('.tool-stack-summary').textContent = label + ' · ' + count;
    }

    function refreshToolSummary(contentEl) {
      if (!contentEl) return;
      const stack = directChildByClass(contentEl, 'tool-stack');
      if (stack) updateToolSummary(stack);
    }

    function renderTurnProgress(contentEl, progress, options) {
      if (!TURN_PROGRESS || typeof TURN_PROGRESS.renderTurnProgress !== 'function') return null;
      return TURN_PROGRESS.renderTurnProgress(document, contentEl, progress, options);
    }

    function settleTurnProgress(contentEl, hasFinalText, fallbackTools) {
      if (!TURN_PROGRESS || typeof TURN_PROGRESS.settleTurnProgress !== 'function') return;
      TURN_PROGRESS.settleTurnProgress(document, contentEl, hasFinalText, fallbackTools);
    }

    function removeTurnProgress(contentEl) {
      if (!TURN_PROGRESS || typeof TURN_PROGRESS.removeTurnProgress !== 'function') return;
      TURN_PROGRESS.removeTurnProgress(contentEl);
    }

    function ensureSettledExplainBar(contentEl) {
      if (!contentEl) return null;
      if (directChildByClass(contentEl, 'turn-progress-live')) return null;
      const existing = directChildByClass(contentEl, 'turn-explain-settled-row');
      if (existing) return existing;
      const explainApi = (typeof window !== 'undefined' && window.MultiCCChatTurnExplain)
        || (typeof globalThis !== 'undefined' && globalThis.MultiCCChatTurnExplain)
        || null;
      if (!explainApi || typeof explainApi.createTriggerButton !== 'function') return null;
      const btn = explainApi.createTriggerButton(document, { contentEl });
      if (!btn) return null;
      const row = document.createElement('div');
      row.className = 'turn-explain-settled-row';
      row.appendChild(btn);
      const anchor = directChildByClass(contentEl, 'msg-usage')
        || directChildByClass(contentEl, 'msg-timing')
        || directChildByClass(contentEl, 'tool-trajectory');
      if (anchor && typeof contentEl.insertBefore === 'function') {
        contentEl.insertBefore(row, anchor);
      } else {
        contentEl.appendChild(row);
      }
      return row;
    }

    function appendToolCard(contentEl, card) {
      const stack = getToolStack(contentEl);
      stack.appendChild(card);
      updateToolSummary(stack);
      if (stack.open) stack.scrollTop = stack.scrollHeight;
      return card;
    }

    function createToolCard(name, id) {
      const toolName = asText(name || 'Tool');
      const card = document.createElement('div');
      card.className = 'tool-card tool-running';
      if (id) card.dataset.toolId = asText(id);

      const header = document.createElement('div');
      header.className = 'tool-header';
      const icon = document.createElement('span');
      icon.className = 'tool-icon';
      icon.textContent = TOOL_ICONS[toolName] || (isStepToolName(toolName) ? '☑' : '⚙');
      const nameEl = document.createElement('span');
      nameEl.className = 'tool-name';
      nameEl.textContent = toolName;
      const description = document.createElement('span');
      description.className = 'tool-desc';
      description.textContent = 'running';
      const arrow = document.createElement('span');
      arrow.className = 'tool-arrow';
      arrow.textContent = '▶';
      header.appendChild(icon);
      header.appendChild(nameEl);
      header.appendChild(description);
      header.appendChild(arrow);
      header.onclick = () => card.classList.toggle('open');

      const body = document.createElement('div');
      body.className = 'tool-body';
      const input = document.createElement('pre');
      input.className = 'tool-input';
      body.appendChild(input);
      card.appendChild(header);
      card.appendChild(body);
      return card;
    }

    function findMsgContent(node) {
      let cur = node;
      while (cur) {
        if (cur.classList && cur.classList.contains('msg-content')) return cur;
        cur = cur.parentNode || null;
      }
      return null;
    }

    function removeStepsProgress(contentEl) {
      if (!contentEl) return;
      const existing = directChildByClass(contentEl, 'tool-steps-live');
      if (existing) existing.remove();
    }

    function renderStepsProgress(contentEl, steps) {
      if (!contentEl || !Array.isArray(steps) || !steps.length) return null;
      let panel = directChildByClass(contentEl, 'tool-steps-live');
      if (!panel) {
        panel = document.createElement('div');
        panel.className = 'tool-steps-live';
        const stack = directChildByClass(contentEl, 'tool-stack');
        if (stack && typeof contentEl.insertBefore === 'function') contentEl.insertBefore(panel, stack);
        else contentEl.appendChild(panel);
      }
      const done = steps.filter(step => step.status === 'done').length;
      const translated = translate ? translate('toolStepsProgress', { done, total: steps.length }) : '';
      const headerText = (translated && translated !== 'toolStepsProgress')
        ? translated
        : `执行进度 · ${done}/${steps.length}`;
      const children = [];
      const header = document.createElement('div');
      header.className = 'tool-steps-header';
      header.textContent = headerText;
      children.push(header);
      for (const step of steps) {
        const row = document.createElement('div');
        row.className = `tool-step-row step-${step.status}`;
        const icon = document.createElement('span');
        icon.className = 'tool-step-icon';
        icon.textContent = STEP_STATUS_ICONS[step.status] || '○';
        const title = document.createElement('span');
        title.className = 'tool-step-title';
        title.textContent = step.title;
        row.appendChild(icon);
        row.appendChild(title);
        children.push(row);
      }
      if (typeof panel.replaceChildren === 'function') panel.replaceChildren(...children);
      else {
        panel.textContent = '';
        for (const child of children) panel.appendChild(child);
      }
      return panel;
    }

    function refreshLiveStepsFromContent(contentEl) {
      if (!contentEl || typeof contentEl.querySelectorAll !== 'function') return;
      const cards = Array.from(contentEl.querySelectorAll('.tool-card'));
      const snapshots = cards.map(c => c && c._multiccToolSnapshot).filter(Boolean);
      if (!snapshots.length) return;
      const steps = extractLatestStepsFromTools(snapshots);
      if (steps) renderStepsProgress(contentEl, steps);
      else removeStepsProgress(contentEl);
    }

    function updateToolInput(toolState) {
      if (!toolState || !toolState.card) return;
      const input = toolState.card.querySelector('.tool-input');
      const description = toolState.card.querySelector('.tool-desc');
      if (!input) return;
      const settled = !toolState.card.classList.contains('tool-running') || Number.isFinite(toolState.endedAt);
      const trimmedInput = String(toolState.inputJson || '').trim();
      if (trimmedInput && !trimmedInput.endsWith('}') && !trimmedInput.endsWith(']')) {
        input.textContent = asText(toolState.inputJson);
        return;
      }
      try {
        const parsed = JSON.parse(trimmedInput || '{}');
        toolState.card._multiccToolSnapshot = {
          name: toolState.name,
          input: parsed,
          result: toolState.resultText,
        };
        // Thinking (reasoning) is prose, not a tool invocation — show its text
        // verbatim instead of a {"text":"…"} JSON blob, and preview it in the desc.
        const nameEl = toolState.card.querySelector('.tool-name');
        if (nameEl && nameEl.textContent === 'Thinking' && typeof parsed.text === 'string') {
          input.textContent = parsed.text;
          if (description && !settled) description.textContent = truncate(parsed.text.replace(/\s+/g, ' ').trim(), 60);
          return;
        }
        const summary = extractToolSummary(toolState.name, parsed);
        if (summary && description && !settled) description.textContent = truncate(summary, 60);
        input.textContent = renderToolInput(toolState.name, parsed);
        if (isStepListToolName(toolState.name)) {
          const steps = normalizeStepItems(parsed);
          const contentEl = findMsgContent(toolState.card);
          if (steps && contentEl) renderStepsProgress(contentEl, steps);
        } else if (isTaskStepToolName(toolState.name)) {
          const contentEl = findMsgContent(toolState.card);
          if (contentEl) refreshLiveStepsFromContent(contentEl);
        }
      } catch (_) {
        input.textContent = asText(toolState.inputJson);
      }
    }

    function appendResultBlock(body, value, isError) {
      const label = document.createElement('div');
      label.className = 'tool-result-label tool-result-owned' + (isError ? ' error' : '');
      label.textContent = isError ? 'Error:' : 'Result:';
      const result = document.createElement('pre');
      result.className = 'tool-result-owned';
      result.textContent = truncate(value, 2000);
      body.appendChild(label);
      body.appendChild(result);
    }

    function addToolResult(toolState, value, isError) {
      if (!toolState || !toolState.card) return;
      toolState.resultText = asText(value);
      if (toolState.card._multiccToolSnapshot) {
        toolState.card._multiccToolSnapshot.result = toolState.resultText;
      }
      toolState.card.classList.remove('tool-running');
      toolState.card.dataset.toolError = isError ? '1' : '0';
      updateToolSummary(toolState.card.parentNode);
      if (isTaskStepToolName(toolState.name)) {
        const contentEl = findMsgContent(toolState.card);
        if (contentEl) refreshLiveStepsFromContent(contentEl);
      }
      const body = toolState.card.querySelector('.tool-body');
      if (!body) return;
      // A repeated tool_result is an upsert, not a second result block.
      for (const old of Array.from(body.querySelectorAll('.tool-result-owned'))) old.remove();
      // Thinking's "result" is its own text again (already shown as the input):
      // settle the card without a second copy of the prose.
      if (isError || toolState.name !== 'Thinking') appendResultBlock(body, value, isError);
      const description = toolState.card.querySelector('.tool-desc');
      if (description) {
        // Timing provenance (DSH-style three-state):
        //   measured — real wall-clock when both startedAt and endedAt are set
        //              (a live tool: content_block_start → tool_result).
        //   unknown  — replay/hydrateTool. The server never persists tool
        //              start/settle timestamps, so we never fabricate "0ms";
        //              we show the plain label with no duration rather than lie.
        const baseLabel = isError ? 'failed' : 'done';
        const ms = (toolState.startedAt && toolState.endedAt)
          ? toolState.endedAt - toolState.startedAt : null;
        description.textContent = humanizeDuration(ms)
          ? baseLabel + ' · ' + humanizeDuration(ms)
          : baseLabel;
      }
    }

    // Turn-internal trajectory (DSH-style lightweight timeline): one strip
    // under the finished assistant bubble, each measured span placed at its
    // real offset and sized by its real duration within the turn's wall-clock
    // window. Two generations of input:
    //   · [timeline] present (server-stamped, every lane): origin is the turn
    //     submit time and the model's own stretches — request in flight,
    //     thinking, output — are drawn as segments alongside the tools, so no
    //     part of the turn is unexplained gray. Thinking pseudo-tools are then
    //     dropped from [tools]: the timeline already carries that span.
    //   · legacy (no timeline): tools only, window from the earliest tool
    //     start, stretched to [turnDurationMs] when that is longer.
    // Only measured spans participate; never a fabricated flat bar.
    // Everything is textContent/style, no HTML parsing.
    const TIMELINE_KINDS = ['request', 'thinking', 'output'];
    function normalizeTimeline(timeline) {
      if (!timeline || typeof timeline !== 'object' || !Number.isFinite(timeline.origin)) return null;
      const spans = (Array.isArray(timeline.spans) ? timeline.spans : []).filter(sp => sp
        && TIMELINE_KINDS.includes(sp.k) && Number.isFinite(sp.s) && Number.isFinite(sp.e) && sp.e >= sp.s);
      return { origin: timeline.origin, spans };
    }

    function renderToolTrajectory(contentEl, tools, turnDurationMs, timeline) {
      if (!contentEl || !contentEl.appendChild) return null;
      const tl = normalizeTimeline(timeline);
      const measured = (Array.isArray(tools) ? tools : []).filter(t =>
        t && Number.isFinite(t.startedAt) && Number.isFinite(t.endedAt) && t.endedAt >= t.startedAt
        && !(tl && t.name === 'Thinking'));
      const modelSpans = tl ? tl.spans : [];
      // One lone span adds nothing a duration suffix doesn't.
      if (measured.length + modelSpans.length < 2) return null;
      for (const old of Array.from(contentEl.querySelectorAll('.tool-trajectory'))) old.remove();
      const starts = measured.map(t => t.startedAt).concat(modelSpans.map(sp => sp.s));
      const ends = measured.map(t => t.endedAt).concat(modelSpans.map(sp => sp.e));
      const t0 = tl ? Math.min(tl.origin, ...starts) : Math.min(...starts);
      const t1 = Math.max(...ends);
      const toolSpan = t1 - t0;
      const wallClock = Math.max(toolSpan,
        Number.isFinite(Number(turnDurationMs)) && Number(turnDurationMs) > toolSpan
          ? Number(turnDurationMs) : 0);
      const span = Math.max(wallClock, 1);
      const wrap = document.createElement('div');
      wrap.className = 'tool-trajectory';
      const track = document.createElement('div');
      track.className = 'tool-trajectory-track';
      const place = (seg, s, e, title) => {
        const left = ((s - t0) / span) * 100;
        const width = Math.max(((e - s) / span) * 100, 0.75);
        seg.style.left = left + '%';
        seg.style.width = Math.min(width, 100 - left) + '%';
        seg.title = title + ' · ' + (humanizeDuration(e - s) || '?');
        track.appendChild(seg);
      };
      const totals = { request: 0, thinking: 0, output: 0 };
      // Model spans first so tool segments paint on top where they touch.
      modelSpans.forEach(sp => {
        const seg = document.createElement('span');
        seg.className = 'tool-trajectory-seg model ' + sp.k;
        totals[sp.k] += sp.e - sp.s;
        place(seg, sp.s, sp.e, sp.k);
      });
      measured.forEach(t => {
        const seg = document.createElement('span');
        // Live snapshots use isError, persisted tools use is_error — accept both.
        seg.className = 'tool-trajectory-seg' + ((t.isError || t.is_error) ? ' error' : '');
        place(seg, t.startedAt, t.endedAt, asText(t.name));
      });
      wrap.appendChild(track);
      const label = document.createElement('div');
      label.className = 'tool-trajectory-label';
      let text = '⏱ ' + measured.length + ' tools · ' + humanizeDuration(wallClock) + ' wall-clock';
      if (tl) {
        for (const k of TIMELINE_KINDS) {
          if (totals[k] > 0) text += ' · ' + k + ' ' + (humanizeDuration(totals[k]) || '<1s');
        }
      }
      label.textContent = text;
      wrap.appendChild(label);
      contentEl.appendChild(wrap);
      return wrap;
    }

    function hydrateTool(tool, contentEl) {
      const id = tool.id || tool.tool_use_id || '';
      const card = createToolCard(tool.name || 'Tool', id);
      const state = {
        card,
        inputJson: tool.input == null ? '{}' : JSON.stringify(tool.input),
        name: tool.name || 'Tool',
        id,
        // Server-stamped timing (present on turns persisted after the
        // tool-stamp change): makes replay durations measured instead of
        // unknown. Older sessions have neither — same as before.
        startedAt: Number.isFinite(tool.startedAt) ? tool.startedAt : null,
        endedAt: Number.isFinite(tool.endedAt) ? tool.endedAt : null,
      };
      updateToolInput(state);
      // Thinking persists no result (its text is the input), yet it is finished.
      if (tool.result !== undefined || state.name === 'Thinking') addToolResult(state, tool.result, !!tool.is_error);
      else {
        const description = card.querySelector('.tool-desc');
        const input = tool.input && typeof tool.input === 'object' ? tool.input : {};
        const summary = extractToolSummary(state.name, input);
        if (description && !summary) description.textContent = '?';
      }
      appendToolCard(contentEl, card);
      return state;
    }

    // Which task a message belongs to is decided by the server's task
    // attribution, sometimes a turn after the bubble was rendered. Stamp it on
    // the bubble either way and the quote action can read a message's whole
    // origin — subtask, turn, execution, instant — without a second lookup.
    function stampProvenance(node, source) {
      if (!node || !source) return;
      for (const field of ['taskId', 'taskName', 'taskShortCode', 'turnId', 'auxRunId', 'sourceSessionId', 'sourceMessageId']) {
        if (typeof source[field] === 'string' && source[field]) node.dataset[field] = source[field];
      }
      const ts = Number(source.ts);
      if (Number.isFinite(ts) && ts > 0) node.dataset.ts = String(ts);
      updateTaskTail(node);
    }

    function attachMessageActions(node, message) {
      if (message.clientMsgId) node.dataset.clientMsgId = message.clientMsgId;
      if (!message.id) return;
      node.dataset.msgId = message.id;
      if (message._interim || message.sourceMessageId?.startsWith('live-')) node.dataset.shellInterim = '1';
      // Stash the raw content text so a later duplicate-detection pass can
      // compare "is the previous assistant contained by the latest one" using
      // the original text, not the rendered (markdown/HTML-noisy) textContent.
      if (message.role === 'assistant') {
        try { node.dataset.rawText = asText(message.content); } catch (_) {}
        try { node.dataset.rawTools = stableToolsString(message.tools); } catch (_) {}
      }
      stampProvenance(node, message);
      attachDeleteButton(node);
      attachForkButton(node);
      attachQuoteButton(node);
      settings.attachEmployeeMemory?.(node);
    }

    // A 🔇-prefixed user message is a system-injected "please continue" nudge,
    // not a real user turn. Duplicate detection skips these when backtracking
    // to find the previous assistant (two retries of the same reply are often
    // separated only by such a nudge).
    //
    // The injected card below keeps the `user` class on purpose: this module's
    // own backtracking, the live host's pending-answer anchor and the history
    // selectors all look nodes up by `.msg.user`. `system-inject` is the extra
    // modifier that says "styled as a system card, never counted as a user
    // turn"; the 🔇 glyph stays the card's leading icon so the text test here
    // keeps matching even for a card built by an older host.
    function isInjectedNudgeNode(node) {
      if (!node) return false;
      if (node.dataset.rawText) return false; // assistant nodes carry rawText
      if (!node.classList.contains('user')) return false;
      const text = node.textContent || '';
      return node.classList.contains('system-inject')
        || text.trimStart().startsWith(SYSTEM_INJECT_PREFIX);
    }
    // True for the real user bubbles only: the last-user anchor (per-turn
    // auto-commit checkbox, retry's "resend the original text") must never land
    // on an injected card.
    function isUserMessageNode(node) {
      return !!node && node.classList.contains('user') && !node.classList.contains('system-inject');
    }
    function stableToolsString(tools) {
      try { return JSON.stringify(tools || null); } catch (_) { return ''; }
    }
    // True if prev (an assistant node) is contained by latest content:
    // exact same text, or latest starts with prev's text and prev is long
    // enough (≥16) to avoid short/coincidental matches. Tools must match.
    function assistantNodeContained(prevNode, latestMessage) {
      if (!prevNode || !prevNode.classList.contains('assistant')) return false;
      const prevText = prevNode.dataset.rawText || '';
      const latestText = asText(latestMessage.content);
      if (!prevText || !latestText) return false;
      if (prevText === latestText) return true;
      return prevText.length >= 16 && latestText.startsWith(prevText);
    }
    // Backtrack from a position in the DOM list to the previous *real* assistant
    // node, skipping 🔇 nudge user nodes and interim assistant bubbles. Stops
    // at (and returns null for) a real user message — two same replies to two
    // real user turns must both stay.
    function findPrevAssistantNode(fromNode) {
      let node = fromNode ? fromNode.previousElementSibling : null;
      while (node) {
        if (node.classList.contains('assistant')) {
          // interim/live bubbles are not durable persisted assistants
          if (node.dataset.msgId || node.dataset.rawText) return node;
          node = node.previousElementSibling; continue;
        }
        if (node.classList.contains('user')) {
          if (isInjectedNudgeNode(node)) { node = node.previousElementSibling; continue; }
          return null; // real user turn — stop, do not dedup
        }
        node = node.previousElementSibling;
      }
      return null;
    }

    function renderAssistant(message) {
      const node = document.createElement('div');
      node.className = 'msg assistant';
      const contentEl = document.createElement('div');
      contentEl.className = message.streaming ? 'msg-content streaming-dot' : 'msg-content';
      if (message.content) renderMarkdownInto(contentEl, message.content, true);
      const tools = Array.isArray(message.tools) ? message.tools : [];
      for (const tool of tools) hydrateTool(tool, contentEl);
      const settledProgress = message.turnProgress
        || (!message.streaming && tools.length && TURN_PROGRESS && typeof TURN_PROGRESS.buildFallbackProgressFromTools === 'function'
          ? TURN_PROGRESS.buildFallbackProgressFromTools(tools)
          : null);
      if (settledProgress) {
        renderTurnProgress(contentEl, settledProgress, {
          settled: !message.streaming,
        });
      } else if (!message.streaming && asText(message.content).trim()) {
        ensureSettledExplainBar(contentEl);
      }
      if (message.streaming || !asText(message.content).trim()) {
        const steps = extractLatestStepsFromTools(tools);
        if (steps) renderStepsProgress(contentEl, steps);
      }
      if (message.cancelled) {
        const tag = document.createElement('div');
        tag.className = 'msg system-msg';
        tag.style.cssText = 'font-size:11px;color:var(--chat-danger);padding:2px 0;';
        tag.textContent = '(cancelled)';
        contentEl.appendChild(tag);
      }
      if (message.usage || message.roleUsage) {
        const usage = buildUsageLine(message.usage, message.roleUsage);
        if (usage) contentEl.appendChild(usage);
      }
      const timing = buildTimingLine(message);
      if (timing) contentEl.appendChild(timing);
      // Trajectory on replay too, whenever the persisted tools carry stamps. The
      // wall-clock window spans the whole turn (LLM request + tools) when the
      // server stamped durationMs; otherwise it falls back to the tool window.
      renderToolTrajectory(contentEl, message.tools, message.durationMs, message.timeline);
      // 归属贴在时间行最右端，assistant-only：user / system 没有「哪个模型产出」这回事。
      // 必须在轨迹条之后：轨迹文案行就是它的宿主。
      if (message.role === 'assistant') {
        attachModelAttribution(contentEl, message.modelAttribution);
      }
      node.appendChild(contentEl);
      attachMessageActions(node, message);
      return node;
    }

    // The one and only producer of a user bubble. History replay (renderUser)
    // and the live optimistic send (chat.js addUserMsg) both come through here,
    // so an injected 🔇 message renders as the same card whether it arrives
    // over the socket or with the next page load. Text goes in as textContent —
    // the body is engine-authored and is never markup.
    // 「🤖 无人值守」小卡片：标记消息（历史/实时用户节点）和持久化轨迹行共用
    // 同一张脸，区别只在 classes —— 标记消息仍是 user/system-inject（不是一次
    // 真实用户发言，last-user 锚点不收），轨迹行是居中的静音行。
    function renderUnattendedNode(text, options) {
      const opts = options || {};
      const node = document.createElement('div');
      node.className = opts.trace ? 'msg unattended-trace' : 'msg user system-inject unattended-mark';
      node.dataset.unattendedMark = '1';
      const badge = document.createElement('span');
      badge.className = 'unat-badge';
      badge.textContent = translate ? translate('unattendedBadge') : '🤖 无人值守';
      const body = document.createElement('span');
      body.className = 'unat-mark-text';
      body.textContent = asText(text);
      node.appendChild(badge);
      node.appendChild(body);
      if (opts.id) node.dataset.msgId = opts.id;
      if (opts.clientMsgId) node.dataset.clientMsgId = opts.clientMsgId;
      return node;
    }

    function userMediaUrl(ref, inline) {
      if (USER_MEDIA && typeof USER_MEDIA.buildDownloadUrl === 'function') {
        const built = USER_MEDIA.buildDownloadUrl(ref.path, { inline, withToken });
        if (built) return built;
      }
      if (ref.remoteUrl && /^https?:\/\//i.test(ref.remoteUrl)) return ref.remoteUrl;
      return '';
    }

    function openUserFileMedia(ref) {
      const inlineUrl = userMediaUrl(ref, true);
      if (openAttachmentPreview) {
        openAttachmentPreview({ path: ref.path, name: ref.displayName, url: inlineUrl });
        return;
      }
      const downloadUrl = userMediaUrl(ref, false) || inlineUrl;
      if (downloadUrl && typeof window !== 'undefined' && typeof window.open === 'function') {
        window.open(downloadUrl, '_blank', 'noopener');
      }
    }

    function renderUserMediaInto(node, rawText) {
      const parser = USER_MEDIA && typeof USER_MEDIA.parseUserMessageMedia === 'function'
        ? USER_MEDIA.parseUserMessageMedia
        : null;
      const parsed = parser ? parser(rawText) : null;
      if (!parsed || !parsed.media || !parsed.media.length) {
        node.textContent = rawText;
        return;
      }
      node.dataset.rawText = rawText;
      node.classList.add('has-media');

      if (parsed.displayText) {
        const textEl = document.createElement('div');
        textEl.className = 'user-msg-text';
        textEl.textContent = parsed.displayText;
        node.appendChild(textEl);
      }

      const images = parsed.media.filter(ref => ref.kind === 'image');
      const files = parsed.media.filter(ref => ref.kind !== 'image');

      if (images.length) {
        const grid = document.createElement('div');
        grid.className = 'user-msg-images ' + (images.length === 1 ? 'is-single' : 'is-multi');
        for (const ref of images) {
          const url = userMediaUrl(ref, true);
          const btn = document.createElement('button');
          btn.type = 'button';
          btn.className = 'user-msg-image-btn';
          btn.title = ref.displayName;
          btn.dataset.path = ref.path;
          if (typeof btn.setAttribute === 'function') btn.setAttribute('aria-label', ref.displayName);

          let failed = false;
          const showFallback = () => {
            if (failed) return;
            failed = true;
            btn.className = 'user-msg-file-chip';
            const icon = document.createElement('span');
            icon.className = 'user-msg-file-icon';
            icon.textContent = '🖼';
            const label = document.createElement('span');
            label.className = 'user-msg-file-name';
            label.textContent = ref.displayName;
            if (typeof btn.replaceChildren === 'function') btn.replaceChildren(icon, label);
            else { btn.textContent = ''; btn.appendChild(icon); btn.appendChild(label); }
          };

          if (url) {
            const img = document.createElement('img');
            img.src = url;
            img.alt = ref.displayName;
            img.loading = 'lazy';
            if (typeof img.addEventListener === 'function') {
              img.addEventListener('load', () => { if (onMediaLayoutChange) onMediaLayoutChange(); }, { once: true });
              img.addEventListener('error', showFallback, { once: true });
            }
            btn.appendChild(img);
            if (images.length === 1) {
              const zoom = document.createElement('span');
              zoom.className = 'user-msg-image-zoom';
              zoom.textContent = '🔍';
              btn.appendChild(zoom);
            }
          } else {
            showFallback();
          }

          btn.onclick = event => {
            if (event && typeof event.stopPropagation === 'function') event.stopPropagation();
            if (!failed && url && openLightbox) {
              openLightbox(url, ref.displayName);
            } else if (openAttachmentPreview) {
              openAttachmentPreview({ kind: 'image', url, path: ref.path, name: ref.displayName });
            } else {
              openUserFileMedia(ref);
            }
          };
          grid.appendChild(btn);
        }
        node.appendChild(grid);
      }

      if (files.length) {
        const list = document.createElement('div');
        list.className = 'user-msg-files';
        for (const ref of files) {
          const chip = document.createElement('button');
          chip.type = 'button';
          chip.className = 'user-msg-file-chip';
          chip.title = ref.path;
          chip.dataset.path = ref.path;
          const icon = document.createElement('span');
          icon.className = 'user-msg-file-icon';
          icon.textContent = USER_MEDIA && typeof USER_MEDIA.fileIconFor === 'function'
            ? USER_MEDIA.fileIconFor(ref.path)
            : '📎';
          const label = document.createElement('span');
          label.className = 'user-msg-file-name';
          label.textContent = ref.displayName;
          chip.appendChild(icon);
          chip.appendChild(label);
          chip.onclick = event => {
            if (event && typeof event.stopPropagation === 'function') event.stopPropagation();
            openUserFileMedia(ref);
          };
          list.appendChild(chip);
        }
        node.appendChild(list);
      }
    }

    function createUserNode(text, clientMsgId, timestamp) {
      const unattended = parseUnattendedMarker(text);
      if (unattended) return renderUnattendedNode(unattended.text, { clientMsgId });
      const injected = parseSystemInject(text);
      const node = injected ? renderSystemInject(injected) : document.createElement('div');
      if (!injected) {
        node.className = 'msg user';
        renderUserMediaInto(node, asText(text));
        // The two-argument live path is stamped at submit time. History replay
        // passes a third argument, including undefined, so old records without
        // a persisted ts remain without a fabricated time.
        const shownTimestamp = arguments.length < 3 ? Date.now() : timestamp;
        const timing = buildTimingLine({ role: 'user', ts: shownTimestamp });
        if (timing) node.appendChild(timing);
      }
      if (clientMsgId) node.dataset.clientMsgId = clientMsgId;
      return node;
    }

    // A compact muted card instead of a user bubble: 🔇 + the 【…】 title on one
    // line, the body clamped to a single ellipsized line until the title is
    // clicked (styles in chat-system-inject.css). Plain textContent keeps every
    // newline in the DOM; the expanded rule is what turns them back into lines.
    function renderSystemInject(injected) {
      const node = document.createElement('div');
      node.className = 'msg user system-inject';
      const head = document.createElement('div');
      head.className = 'system-inject-head';
      const icon = document.createElement('span');
      icon.className = 'system-inject-icon';
      icon.textContent = SYSTEM_INJECT_PREFIX;
      const label = document.createElement('span');
      label.className = 'system-inject-label';
      label.textContent = injected.label;
      head.appendChild(icon);
      head.appendChild(label);
      node.appendChild(head);
      if (injected.body) {
        const arrow = document.createElement('span');
        arrow.className = 'system-inject-arrow';
        arrow.textContent = '▶';
        head.appendChild(arrow);
        const body = document.createElement('div');
        body.className = 'system-inject-body';
        body.textContent = injected.body;
        node.appendChild(body);
        head.onclick = () => node.classList.toggle('open');
      }
      return node;
    }

    function renderUser(message) {
      const node = createUserNode(message.content, message.clientMsgId, message.ts);
      // The injected card never carries the 「🔁 后台任务回流」 footnote: its own
      // title already says which background tasks came back.
      if (!node.classList.contains('system-inject')
          && Array.isArray(message.bgToolUseIds) && message.bgToolUseIds.length) {
        const tag = document.createElement('div');
        tag.textContent = '🔁 后台任务回流' + (message.bgToolUseIds.length > 1 ? ` ×${message.bgToolUseIds.length}` : '');
        tag.style.cssText = 'font-size:11px;color:var(--chat-muted);margin-top:6px;border-top:1px dashed rgba(139,164,158,.35);padding-top:4px;';
        node.appendChild(tag);
      }
      attachMessageActions(node, message);
      return node;
    }

    function renderMessage(message) {
      const source = message && typeof message === 'object' ? message : {};
      // UI-only 判定轨迹（kind 'unattended_trace'）：居中静音行，先于角色分支，
      // 因为这类记录没有发言方。正文里的标记由渲染层剥掉，只留一句话。
      if (isUnattendedTrace(source)) {
        return renderUnattendedNode(stripUnattendedMarker(source.content != null ? source.content : source.text), {
          trace: true, id: source.id, clientMsgId: source.clientMsgId,
        });
      }
      if (source.role === 'user') return renderUser(source);
      // 非 user 角色的标记消息（后端若把轨迹存成 system 行）同样画成轨迹行；
      // user 角色的标记消息在 createUserNode 里变成「🤖 无人值守」小卡片。
      const unattended = parseUnattendedMarker(source.content != null ? source.content : source.text);
      if (unattended) {
        return renderUnattendedNode(unattended.text, { trace: true, id: source.id, clientMsgId: source.clientMsgId });
      }
      if (source.role === 'assistant') return renderAssistant(source);
      const node = document.createElement('div');
      node.className = 'msg system-msg';
      node.textContent = source.autoRoute ? autoRouteText(source) : source.content || '';
      // An Auto route note says nothing for some verdicts; keep its slot, draw nothing.
      if (source.autoRoute && !node.textContent) node.hidden = true;
      else if (source.autoRoute) {
        globalThis.MultiCCChatAutoRouteDetail?.decorateNote?.(node, source.autoRoute, { translate: translate || undefined });
      }
      if (source.id) node.dataset.msgId = source.id;
      // The live note carries the same key, so a replay adopts it (no second line).
      if (source.clientMsgId) node.dataset.clientMsgId = source.clientMsgId;
      return node;
    }

    // Persisted Auto route notes (src/chat/auto-route-notes.js) render through
    // the formatter the live note uses, so both read the same in every locale.
    function autoRouteText(source) {
      const controller = globalThis.MultiCCChatEventController
        || (typeof require === 'function' ? require('./chat-event-controller') : null);
      try {
        return controller?.formatAutoRouteNote?.(source.autoRoute, translate || undefined) || '';
      } catch (_) {
        return '';
      }
    }

    function historyElements() {
      return Array.from(messagesEl.querySelectorAll('.msg[data-msg-id]'));
    }

    function findById(id) {
      if (!id) return null;
      return historyElements().find(element => element.dataset.msgId === id) || null;
    }

    function findByClientMsgId(clientMsgId) {
      if (!clientMsgId) return null;
      return Array.from(messagesEl.querySelectorAll('.msg'))
        .find(element => element.dataset.clientMsgId === clientMsgId) || null;
    }

    function visibleIds() {
      return historyElements().map(element => element.dataset.msgId).filter(Boolean);
    }

    function nextVisibleId(excludedId) {
      const node = historyElements().find(element => element.dataset.msgId !== excludedId);
      return node ? node.dataset.msgId : null;
    }

    function removeById(id) {
      const node = findById(id);
      if (node) node.remove();
      return node;
    }

    function hydrateStreamingTools(message, bubble) {
      const cards = new Map();
      if (!message || !Array.isArray(message.tools) || !bubble) return cards;
      const available = Array.from(bubble.querySelectorAll('.tool-card[data-tool-id]'));
      for (const tool of message.tools) {
        const id = tool.id || tool.tool_use_id;
        if (!id) continue;
        const card = available.find(element => element.dataset.toolId === id);
        if (!card) continue;
        cards.set(`history:${id}`, {
          card,
          inputJson: tool.input ? JSON.stringify(tool.input) : '',
          name: tool.name || 'Tool',
          id,
          startedAt: Number.isFinite(tool.startedAt) ? tool.startedAt : null,
          endedAt: Number.isFinite(tool.endedAt) ? tool.endedAt : null,
          isError: !!(tool.isError || tool.is_error),
        });
      }
      return cards;
    }

    function replaceMessageNode(existing, node, hostState = {}) {
      let currentElement = hostState.currentElement || null;
      let lastUserElement = hostState.lastUserElement || null;
      const wasCurrent = currentElement === existing;
      const wasLastUser = lastUserElement === existing;
      existing.replaceWith(node);
      if (wasCurrent) currentElement = node;
      if (wasLastUser) lastUserElement = node;
      return { currentElement, lastUserElement };
    }

    // 本轮回答还挂在列表尾时，代表「待答」的那个节点。它有两种长相：
    // 真流式助手气泡（.msg.assistant，没有持久 id 的那个），以及它出现之前
    // 的「正在处理…」占位（chat-live-ui showThinking 画的 .thinking-bubble）。
    // 占位不是 .msg.assistant，只按助手气泡找会漏掉它 —— 迟到的用户提交就会
    // append 到它后面，问题被画到自己那条回答的下面。取两者中靠后的那个：
    // 真气泡出现后占位会被摘掉，但重连/回填的时序不保证谁先谁后。
    function pendingAnswerAnchor(hostState = {}) {
      const children = Array.from(messagesEl.children);
      let lastCommittedIndex = -1;
      for (let i = children.length - 1; i >= 0; i -= 1) {
        if (children[i]?.dataset?.msgId) {
          lastCommittedIndex = i;
          break;
        }
      }
      const isLiveTailNode = node => {
        if (!node) return false;
        const index = children.indexOf(node);
        if (index < 0) return false;
        if (index > lastCommittedIndex) return true;
        // A promoted on-disk interim streaming tail carries a durable msgId,
        // so it can sit at `lastCommittedIndex` while still actively streaming.
        return node === hostState.currentElement
          && index === lastCommittedIndex
          && !!node.querySelector?.('.streaming-dot');
      };
      const current = hostState.currentElement?.classList?.contains?.('assistant')
        && isLiveTailNode(hostState.currentElement)
        ? hostState.currentElement
        : null;
      const liveCandidate = Array.from(messagesEl.querySelectorAll('.msg.assistant:not([data-msg-id])')).pop() || null;
      const live = isLiveTailNode(liveCandidate) ? liveCandidate : null;
      const thinkingCandidate = messagesEl.querySelector('.thinking-bubble');
      const thinking = isLiveTailNode(thinkingCandidate) ? thinkingCandidate : null;
      let anchor = null;
      for (const node of [current, live, thinking]) {
        const index = node ? children.indexOf(node) : -1;
        if (index < 0) continue;
        if (!anchor || index > children.indexOf(anchor)) anchor = node;
      }
      return anchor;
    }

    function commitMessage(message, hostState = {}) {
      const raw = message && typeof message === 'object' ? message : {};
      // 轨迹行没有发言方：补齐一个 system 角色，让下面的 upsert/去重逻辑照常走。
      const source = isUnattendedTrace(raw) && !raw.role ? { ...raw, role: 'system' } : raw;
      if (!source.id || !source.role) {
        return Object.freeze({
          node: null,
          currentElement: hostState.currentElement || null,
          lastUserElement: hostState.lastUserElement || null,
        });
      }

      const sameSource = node => !source.sourceSessionId || !node?.dataset.sourceSessionId
        || source.sourceSessionId === node.dataset.sourceSessionId;
      let existing = findById(source.id) || findByClientMsgId(source.clientMsgId);
      if (existing && !sameSource(existing)) existing = null;
      if (!existing && !hostState.passive && source.sourceSessionId) {
        existing = findById(`${source.sourceSessionId}:live-${source.taskId || 'turn'}`);
      }
      if (!existing && !hostState.passive && source.role === 'assistant') {
        // A reconnect can promote the live bubble to a persisted interim id.
        // The final commit then has a different durable id, but it still owns
        // that same current-turn DOM node. Prefer the explicit current element
        // before falling back to an unkeyed bubble so the final cannot append a
        // second copy beside its interim representation.
        existing = sameSource(hostState.currentElement) && hostState.currentElement?.classList.contains('assistant')
          ? hostState.currentElement
          : Array.from(messagesEl.querySelectorAll('.msg.assistant:not([data-msg-id])')).filter(sameSource).pop() || null;
      }
      if (!existing && !hostState.passive && source.role === 'assistant') {
        // The reconnect retagged the live bubble with the interim id, so the
        // unkeyed-bubble fallback above misses it. The final commit of that same
        // turn carries the full text, which starts with the interim snapshot —
        // adopt the latest keyed assistant node when its raw text is a strict
        // prefix of the incoming commit (same turn, different durable id).
        const incomingText = asText(source.content);
        if (incomingText) {
          const keyed = Array.from(messagesEl.querySelectorAll('.msg.assistant[data-msg-id]'));
          const last = keyed[keyed.length - 1] || null;
          if (last && sameSource(last) && last.dataset.msgId !== source.id
              && (last.dataset.rawText || '').length >= 8
              && incomingText.startsWith(last.dataset.rawText)
              && stableToolsString(source.tools) === (last.dataset.rawTools || stableToolsString(null))) {
            existing = last;
          }
        }
      }

      const node = renderMessage(source);
      if (!existing) {
        // Duplicate-guard: a 🔇-nudge-separated retry produces the same (or a
        // longer, containing) assistant reply as the previous turn. Drop the
        // older copy so the user sees only the latest. Never crosses a real
        // user message (findPrevAssistantNode stops there).
        if (!hostState.passive && source.role === 'assistant') {
          const prev = findPrevAssistantNode(messagesEl.lastElementChild);
          if (prev && sameSource(prev) && assistantNodeContained(prev, source)
              && stableToolsString(source.tools) === (prev.dataset.rawTools || stableToolsString(null))) {
            prev.remove();
          }
        }
        // 迟到的用户提交不能落在流式回答下面：队列消息 started 之后才回填的
        // chat_msg_meta、queued:false 广播丢失后的补画，都可能晚于 message_start
        // ——那时流式助手气泡已经在列表尾了。插入位在它之前（同 App 侧
        // userBubbleInsertIndex 的 web 版）。
        if (source.role === 'user') {
          const streamingTail = pendingAnswerAnchor(hostState);
          if (streamingTail) {
            messagesEl.insertBefore(node, streamingTail);
            return Object.freeze({
              node,
              currentElement: hostState.currentElement || null,
              lastUserElement: isUserMessageNode(node) ? node : (hostState.lastUserElement || null),
            });
          }
        }
        messagesEl.appendChild(node);
        return Object.freeze({
          node,
          currentElement: hostState.currentElement || null,
          lastUserElement: isUserMessageNode(node) ? node : (hostState.lastUserElement || null),
        });
      }

      const next = replaceMessageNode(existing, node, hostState);
      return Object.freeze({ node, ...next });
    }

    function commitSourcePage(sourceSessionId, messages) {
      const ids = new Set(messages.map(m => m.id));
      for (const node of Array.from(messagesEl.querySelectorAll('.msg[data-msg-id]'))) {
        if (node.dataset.sourceSessionId === sourceSessionId && node.dataset.shellInterim === '1'
            && !ids.has(node.dataset.msgId)) node.remove();
      }
      for (const message of messages) commitMessage(message, { passive: true });
    }

    function clearSource(sourceSessionId) {
      for (const node of Array.from(messagesEl.querySelectorAll('.msg[data-msg-id]'))) {
        if (node.dataset.sourceSessionId === sourceSessionId) node.remove();
      }
    }

    function reorderAuthoritativeNodes(plan, currentElement) {
      const messages = Array.isArray(plan.messages) ? plan.messages : [];
      const ordered = [];
      const seen = new Set();
      const authoritativeIds = new Set();
      const tail = messages[messages.length - 1];
      let streamingTailNode = null;
      for (const message of messages) {
        if (message && message.id) authoritativeIds.add(message.id);
        let node = message && message.id ? findById(message.id) : null;
        if (!node && message === tail && message?.role === 'assistant' && message.streaming) {
          node = currentElement?.classList.contains('assistant')
            ? currentElement
            : Array.from(messagesEl.querySelectorAll('.msg.assistant:not([data-msg-id])')).pop() || null;
          streamingTailNode = node;
        }
        if (!node || seen.has(node)) continue;
        seen.add(node);
        ordered.push(node);
      }
      if (!ordered.length) return;

      const children = Array.from(messagesEl.children);
      let orderedIndex = 0;
      const nextChildren = [];
      for (const child of children) {
        const isAuthoritativeSlot = authoritativeIds.has(child.dataset.msgId)
          || (streamingTailNode && child === streamingTailNode);
        if (!isAuthoritativeSlot) {
          nextChildren.push(child);
          continue;
        }
        // Replace every authoritative page slot in-place. Extra slots are stale
        // duplicate DOM nodes and are deliberately dropped.
        if (orderedIndex < ordered.length) nextChildren.push(ordered[orderedIndex++]);
      }
      while (orderedIndex < ordered.length) nextChildren.push(ordered[orderedIndex++]);
      messagesEl.replaceChildren(...nextChildren);
    }

    function applyPlan(plan, hostState = {}) {
      let currentElement = hostState.currentElement || null;
      let lastUserElement = hostState.lastUserElement || null;
      if (plan.hasMore) messagesEl.querySelector('.history-start-hint')?.remove();
      for (let index = 0; index < plan.operations.length; index += 1) {
        const operation = plan.operations[index];
        try {
          let existing = operation.id ? findById(operation.id) : null;
          if (!existing && operation.message?.clientMsgId) {
            existing = findByClientMsgId(operation.message.clientMsgId);
          }
          if (!existing && operation.kind === 'stream-tail') {
            if (currentElement?.classList.contains('assistant') && !currentElement.dataset.msgId) {
              existing = currentElement;
            } else {
              existing = Array.from(messagesEl.querySelectorAll('.msg.assistant:not([data-msg-id])')).pop() || null;
            }
          }
          if (!existing && operation.message?.role === 'assistant'
              && operation.message?.streaming && plan.streamingTail
              && currentElement?.classList.contains('assistant')) {
            // The server promotes an on-disk interim to the sole authoritative
            // streaming tail. During a forced WebSocket reconnect the browser
            // still owns the pre-disconnect id-less bubble; adopt and retag it
            // instead of appending a second cumulative assistant message.
            existing = currentElement;
          }
          if (!existing && operation.message?.role === 'assistant'
              && !operation.message?.streaming) {
            // Reconnect landing between turn finalize and the commit meta: the
            // browser still holds the just-finished id-less live bubble while
            // the authoritative page already carries that same message with its
            // durable id. Adopt the live bubble when the texts agree (identical,
            // or one is a long-enough prefix of the other) — or, for a tool-only
            // turn with no prose, when every live tool card id appears in the
            // persisted message's tools — instead of appending a second copy.
            const liveBubble = currentElement?.classList.contains('assistant') && !currentElement.dataset.msgId
              ? currentElement
              : Array.from(messagesEl.querySelectorAll('.msg.assistant:not([data-msg-id])')).pop() || null;
            if (liveBubble) {
              const incoming = asText(operation.message.content);
              const live = String(hostState.currentText || '');
              const textMatches = !!(incoming && live && (incoming === live
                  || (live.length >= 16 && incoming.startsWith(live))
                  || (incoming.length >= 16 && live.startsWith(incoming))));
              const incomingToolIds = !incoming && Array.isArray(operation.message.tools)
                ? operation.message.tools.map(t => t && (t.id || t.tool_use_id)).filter(Boolean)
                : [];
              const liveToolIds = incomingToolIds.length
                ? Array.from(liveBubble.querySelectorAll('.tool-card[data-tool-id]'))
                    .map(el => el.dataset.toolId).filter(Boolean)
                : [];
              const toolsMatch = incomingToolIds.length > 0 && liveToolIds.length > 0
                && liveToolIds.every(id => incomingToolIds.includes(id));
              if (textMatches || toolsMatch) {
                existing = liveBubble;
              }
            }
          }
          const node = renderMessage(operation.message);
          if (existing) {
            const next = replaceMessageNode(existing, node, { currentElement, lastUserElement });
            currentElement = next.currentElement;
            lastUserElement = next.lastUserElement;
          } else {
            // Mirror commitMessage's append branch — ordering guard included.
            // A user message that only reaches the client now (a queued send
            // draws no bubble until chat_msg_meta backfills, and a reconnect
            // replays the authoritative page over a browser that never drew it)
            // must land above the streaming answer it belongs to, never below
            // it. Without this the bubble is appended past the live tail and the
            // question shows up underneath its own answer.
            const streamingTail = operation.message?.role === 'user'
              ? pendingAnswerAnchor({ currentElement })
              : null;
            if (streamingTail) messagesEl.insertBefore(node, streamingTail);
            else messagesEl.appendChild(node);
            // A freshly appended user bubble is the new last-user element, so the
            // host can re-attach the per-turn auto-commit checkbox after a reload.
            // An injected 🔇 card is not one — it must not steal that anchor.
            if (isUserMessageNode(node)) lastUserElement = node;
          }
        } catch (error) {
          warn('[multicc] history view skipped message', index, error);
        }
      }

      // A reconnect page is authoritative for the relative order of every
      // persisted message it contains. Missing messages may have been absent
      // from another window while later assistant frames were still rendered;
      // move keyed nodes into canonical server order instead of merely appending
      // the missing bubbles after newer content.
      reorderAuthoritativeNodes(plan, currentElement);

      let streamingTail = null;
      if (plan.streamingTail) {
        const element = plan.streamingTail.id
          ? findById(plan.streamingTail.id)
          : Array.from(messagesEl.querySelectorAll('.msg.assistant')).pop() || null;
        if (element) {
          const message = Array.from(plan.messages).reverse().find(candidate =>
            candidate.role === 'assistant'
            && (!plan.streamingTail.id || candidate.id === plan.streamingTail.id));
          streamingTail = Object.freeze({
            element,
            content: plan.streamingTail.content,
            turnId: plan.streamingTail.turnId || (typeof message?.turnId === 'string' && message.turnId ? message.turnId : null),
            toolCards: hydrateStreamingTools(message, element),
          });
        }
      }
      return Object.freeze({ currentElement, lastUserElement, streamingTail });
    }

    function prependMessages(messages) {
      if (!Array.isArray(messages) || !messages.length) return 0;
      const firstChild = messagesEl.firstElementChild;
      const previousHeight = messagesEl.scrollHeight;
      const previousTop = messagesEl.scrollTop;
      const fragment = document.createDocumentFragment();
      const pageIds = new Set();
      let inserted = 0;
      for (const message of messages) {
        if (message.id && (pageIds.has(message.id) || findById(message.id))) continue;
        try {
          fragment.appendChild(renderMessage(message));
          inserted += 1;
          if (message.id) pageIds.add(message.id);
        } catch (error) {
          warn('[multicc] history view skipped older message', error);
        }
      }
      messagesEl.insertBefore(fragment, firstChild);
      messagesEl.scrollTop = previousTop + (messagesEl.scrollHeight - previousHeight);
      return inserted;
    }

    function createAssistantBubble(streaming = true) {
      const node = document.createElement('div');
      node.className = 'msg assistant';
      const content = document.createElement('div');
      content.className = 'msg-content';
      if (streaming) content.classList.add('streaming-dot');
      node.appendChild(content);
      messagesEl.appendChild(node);
      return node;
    }

    function clearMessages() {
      messagesEl.replaceChildren();
    }

    function syncSettledTurnProgressOnTag(node, role, source) {
      if (role !== 'assistant' || !node || !source?.turnProgress) return;
      const contentEl = node.querySelector?.('.msg-content');
      if (contentEl && !directChildByClass(contentEl, 'turn-progress-live')) {
        renderTurnProgress(contentEl, source.turnProgress, { settled: true });
      }
    }

    function tagLatestMessage(role, id, clientMsgId, source = {}) {
      if (!id) return null;
      const clientNode = findByClientMsgId(clientMsgId);
      if (clientNode) {
        if (!clientNode.dataset.msgId) {
          clientNode.dataset.msgId = id;
          stampProvenance(clientNode, source);
          attachDeleteButton(clientNode);
          attachForkButton(clientNode);
          attachQuoteButton(clientNode);
        }
        syncSettledTurnProgressOnTag(clientNode, role, source);
        return clientNode;
      }
      // A role-tagged commit whose body never reached this client tags the last
      // node of that role — but never an injected 🔇 card, which is a user node
      // only for the backtracking selectors above.
      const selector = role === 'user' ? '.msg.user:not(.system-inject)' : '.msg.assistant';
      const nodes = messagesEl.querySelectorAll(selector);
      const node = nodes[nodes.length - 1];
      if (!node || node.dataset.msgId) {
        syncSettledTurnProgressOnTag(node, role, source);
        return node || null;
      }
      node.dataset.msgId = id;
      stampProvenance(node, source);
      attachDeleteButton(node);
      attachForkButton(node);
      attachQuoteButton(node);
      syncSettledTurnProgressOnTag(node, role, source);
      return node;
    }

    // Task attribution for a finished turn arrives after its bubbles are already
    // on screen. Apply it in place — re-rendering the page for a metadata patch
    // would fight the live tail, scroll position and in-flight edits.
    function annotateAttribution(records) {
      if (!Array.isArray(records)) return 0;
      let applied = 0;
      for (const record of records) {
        if (!record || !record.id) continue;
        const node = findById(record.id)
          || historyElements().find(candidate => candidate.dataset.sourceMessageId === record.id);
        if (!node) continue;
        stampProvenance(node, record);
        applied += 1;
      }
      return applied;
    }

    // 实时轨迹广播（chat_msg_meta kind=unattended_trace，或后端单独开的
    // unattended_trace 帧）直接落到列表尾。两条路径 + 重连重放都走这里：
    // 有 id 按 id 复用节点；只有文本时按最后一条轨迹行比对，
    // 保证同一条判定不会被画两遍。
    function appendUnattendedTrace(trace) {
      const source = trace && typeof trace === 'object' ? trace : { content: asText(trace) };
      const id = source.id ? String(source.id) : '';
      if (id) {
        const existing = findById(id);
        if (existing) return existing;
      }
      const text = stripUnattendedMarker(source.content != null ? source.content : source.text);
      const last = Array.from(messagesEl.querySelectorAll('.unattended-trace')).pop() || null;
      if (!id && last && (last.dataset.unattendedText || '') === text) return last;
      const node = renderUnattendedNode(text, { trace: true, id: id || null });
      node.dataset.unattendedText = text;
      messagesEl.appendChild(node);
      return node;
    }

    return Object.freeze({
      addToolResult,
      annotateAttribution,
      appendToolCard,
      appendUnattendedTrace,
      applyPlan,
      clearMessages,
      commitMessage,
      commitSourcePage,
      clearSource,
      createAssistantBubble,
      createToolCard,
      createUserNode,
      ensureSettledExplainBar,
      findByClientMsgId,
      findById,
      getToolStack,
      nextVisibleId,
      pendingAnswerAnchor,
      prependMessages,
      refreshToolSummary,
      removeById,
      removeStepsProgress,
      removeTurnProgress,
      renderCurrentText,
      renderMessage,
      renderStepsProgress,
      renderToolTrajectory,
      renderTurnProgress,
      settleTurnProgress,
      tagLatestMessage,
      updateToolInput,
      visibleIds,
    });
  }

  return Object.freeze({
    createHistoryView, parseSystemInject,
    parseUnattendedMarker, stripUnattendedMarker, isUnattendedTrace, UNATTENDED_MARKER,
    extractToolSummary, normalizeStepItems, extractLatestStepsFromTools, isStepToolName, renderToolInput,
  });
});
