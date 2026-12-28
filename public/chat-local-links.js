(function attachMultiCCChatLocalLinks(global) {
  'use strict';

  // Assistant output may also link to local files, either as a bare absolute path
  // (/Users/…/x.dart) or prefixed with the server origin (http://127.0.0.1:3000/Users/…)
  // because the agent knows MULTICC_BASE_URL. Opening such a link navigates to a
  // route the server does not have (404). Rewrite the href to stream the file
  // through /api/download instead, and drop the origin from the visible label so
  // the link reads as the file path it actually points at.
  const _LOCAL_LINK_RE = /^(?:file:\/\/|\/(?:tmp|Users|home|var|private|opt|Volumes|mnt|root|data)\/|[A-Za-z]:[\\/])/;

  // A bare word or host is too ambiguous. Match common files without a
  // directory, and allow project-specific names when a path is explicit.
  const BARE_FILE = /^(?:readme|license|makefile|dockerfile|.+\.(?:md|markdown|mdx|txt|log|csv|tsv|json|jsonl|yaml|yml|toml|xml|html?|css|js|mjs|cjs|ts|tsx|jsx|vue|py|rs|go|dart|java|kt|swift|c|cpp|h|hpp|sh|sql|diff|patch|pdf|docx?|xlsx?|pptx?|zip|tar|gz|7z|rar|png|jpe?g|gif|webp|svg|bmp|avif|heic|mp3|wav|m4a|mp4|mov|webm|mkv))$/i;
  const SITE_ROUTE = /^(?:(?:api|artifacts|services|plugins|share)\/|(?:air|artifacts|chat|events|fleet-share|index|ios-ota|memo|newcomer-demo|service-routes|task-entry|test-voice-realtime|wechat)\.html$)/i;

  // Work with the original attribute. The browser's .href/.src would already
  // have resolved it against chat.html's <base href="/"> and lost the intent.
  function resolveRelativeFilePath(cwd, href) {
    if (typeof cwd !== 'string' || !cwd || typeof href !== 'string' || !href) return null;
    const windows = /^[a-z]:[\\/]/i.test(cwd);
    if (!windows && !/^\/(?!\/)/.test(cwd)) return null;
    let file;
    try {
      // Strip URL components *before* decoding so %23, %3F and + survive.
      file = decodeURIComponent(href.trim().split(/[?#]/, 1)[0])
        .replace(/\\/g, '/').replace(/:\d+(?::\d+)?$/, '');
    } catch (_) { return null; }
    // /api/download may retry a percent-decoded path when a file is missing.
    // Don't let that second pass introduce a separator or a parent segment.
    if (!file || file.startsWith('/') || file.startsWith('~/') || file.endsWith('/')) return null;
    if (/[:\x00-\x1f\x7f]|%(?:2e|2f|5c|00)|(?:^|\/)\.{1,2}$/i.test(file)) return null;
    if (!file.includes('/') && !BARE_FILE.test(file)) return null;
    const parts = [];
    for (const part of file.split('/')) {
      if (!part || part === '.') continue;
      if (part === '..') {
        if (!parts.length) return null;
        parts.pop();
      } else {
        if (windows && /[. ]$/.test(part)) return null;
        parts.push(part);
      }
    }
    if (SITE_ROUTE.test(parts.join('/'))) return null;
    const separator = windows ? '\\' : '/';
    const base = windows ? cwd.replace(/\//g, '\\') : cwd;
    return base.replace(/[\\/]+$/, '') + separator + parts.join(separator);
  }

  function relativeFileKind(path) {
    // The classifier also accepts URLs, but here # and ? are decoded filename
    // characters. They must not hide the real extension (e.g. a.pdf%23b.html).
    return global.MultiCCUserMessageMedia?.classifyAttachmentKind(path.replace(/[?#]/g, '_'));
  }

  function stripServerOrigin(value) {
    if (!/^https?:\/\//i.test(value)) return value;
    try {
      const url = new URL(value);
      if (url.origin === location.origin) return url.pathname + url.search;
    } catch (_) { /* keep raw on malformed input */ }
    return value;
  }

  function fixupLocalFileLinks(root, cwd) {
    if (!root) return;
    const withToken = (typeof window !== 'undefined' && window.withToken) || (url => url);
    root.querySelectorAll('a[href]').forEach(link => {
      if (link.dataset.fileFixed) return;
      const raw = link.getAttribute('href') || '';
      const p = stripServerOrigin(raw);
      const relativePath = resolveRelativeFilePath(cwd, raw);
      if (!relativePath && !_LOCAL_LINK_RE.test(p)) return;
      link.dataset.fileFixed = '1';
      // Windows RFC 8089 file:///C:/... URIs carry a leading slash before the drive letter.
      const path = relativePath || p
        .replace(/^file:\/\/\/(?=[A-Za-z]:[\\/])/, '')
        .replace(/^file:\/\//, '');
      link.href = global.MultiCCUserMessageMedia?.buildDownloadUrl(path, { withToken, machineScope: global.MultiCCMachineScope })
        || withToken('/api/download?path=' + encodeURIComponent(path));
      if (relativePath && global.MultiCCAttachmentPreview?.open) {
        // Preserve native open-in-new-tab, context menu and download behavior.
        link.addEventListener('click', event => {
          if (event.defaultPrevented || event.button !== 0 ||
              event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
          const kind = relativeFileKind(path);
          if (global.MultiCCAttachmentPreview.open({ path, kind }, { withToken })) event.preventDefault();
        });
      }
      // If the link text is the whole origin-prefixed URL, trim it to the file path;
      // an already-short label (file name) stays as-is.
      if (!relativePath && link.textContent.includes('://')) link.textContent = path;
      link.title = path;
    });
  }

  global.MultiCCChatLocalLinks = { fixupLocalFileLinks, stripServerOrigin, resolveRelativeFilePath, relativeFileKind };
})(typeof window !== 'undefined' ? window : globalThis);
