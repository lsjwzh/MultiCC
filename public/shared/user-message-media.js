'use strict';

// Shared parser for media & uploaded attachment paths inside user messages.
// Mirrors app/lib/utils/user_message_media.dart so Web and Flutter App render
// the exact same user bubbles (inline image thumbnails + clickable file chips)
// while leaving plain code/document paths in normal prose untouched.
(function attachUserMessageMedia(root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.MultiCCUserMessageMedia = api;
})(typeof window !== 'undefined' ? window : globalThis, function createApi() {
  const IMAGE_EXTS = new Set([
    'png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'heic', 'heif', 'avif', 'svg',
  ]);
  const VIDEO_EXTS = new Set(['mp4', 'webm', 'mov', 'm4v', 'ogv']);
  const AUDIO_EXTS = new Set(['mp3', 'wav', 'ogg', 'm4a', 'aac', 'flac', 'opus']);
  const PDF_EXTS = new Set(['pdf']);
  const TEXT_EXTS = new Set([
    'txt', 'md', 'markdown', 'json', 'jsonl', 'csv', 'tsv', 'xml', 'yaml', 'yml',
    'log', 'ini', 'toml', 'env', 'conf', 'cfg', 'js', 'mjs', 'cjs', 'ts', 'tsx',
    'jsx', 'py', 'rs', 'go', 'java', 'kt', 'swift', 'dart', 'c', 'cc', 'cpp', 'h',
    'hpp', 'cs', 'rb', 'php', 'sh', 'bash', 'zsh', 'sql', 'html', 'htm', 'css',
    'scss', 'less', 'vue', 'svelte', 'diff', 'patch',
  ]);

  const ANNOTATION_BLOCK_RE = /\[annotation\][\s\S]*?\[\/annotation\]/gi;
  const MARKDOWN_LINK_RE = /(!?)\[([^\]]*)\]\((?:<([^>\r\n]+)>|([^\s)\r\n]+))\)/g;
  const DOWNLOAD_URL_RE = /(?:https?:\/\/[^\s"'`<>()\[\]{}，。；、（）【】《》“”‘’]+)?\/api\/download\?[^\s"'`<>()\[\]{}，。；、（）【】《》“”‘’]+/g;
  const BARE_LOCAL_PATH_RE = /(?:file:\/\/\/[^\s"'`<>()\[\]{}，。；、（）【】《》“”‘’]+|\/(?:tmp|Users|home|var|private|opt|Volumes|mnt|root|data)\/[^\s"'`<>()\[\]{}，。；、（）【】《》“”‘’]+|[A-Za-z]:[\\/][^\s"'`<>()\[\]{}，。；、（）【】《》“”‘’]+)/g;

  const UNIX_ABS_PREFIX_RE = /^\/(?:tmp|Users|home|var|private|opt|Volumes|mnt|root|data)\//;
  const WINDOWS_ABS_PREFIX_RE = /^[A-Za-z]:[\\/]/;
  const UPLOADED_TEMP_BASENAME_RE = /^multicc_\d+_[0-9a-fA-F]+\.[A-Za-z0-9]+$/;
  const ATTACHMENT_LINE_PREFIX_RE = /^\s*(?:附件|Attachments?)\s*[:：]/i;
  const EMPTY_ATTACHMENT_LINE_RE = /^\s*(?:附件|Attachments?)\s*[:：]\s*$/i;
  const ATTACHMENT_PREFIX_BEFORE_PATH_RE = /^(?:附件|Attachments?)\s*[:：]$/i;
  const TRAILING_PUNCT_RE = /[.,;:!?]+$/;
  const BOUNDARY_CHAR_RE = /[\s"'`<>()\[\]{}，。；、：（）【】《》“”‘’]/;

  function extensionOf(pathOrName) {
    const raw = String(pathOrName || '').trim();
    if (!raw) return '';
    const cleaned = raw.split(/[?#]/)[0];
    const base = basenameOf(cleaned);
    const dot = base.lastIndexOf('.');
    if (dot <= 0 || dot === base.length - 1) return '';
    return base.slice(dot + 1).toLowerCase();
  }

  function basenameOf(filePath) {
    const raw = String(filePath || '');
    const trimmed = raw.replace(/[\\/]+$/, '');
    if (!trimmed) return raw;
    const parts = trimmed.split(/[\\/]/);
    return parts.length && parts[parts.length - 1] ? parts[parts.length - 1] : raw;
  }

  function isImageAttachmentPath(pathOrName, mimeType) {
    const mime = String(mimeType || '').trim().toLowerCase();
    if (mime.startsWith('image/')) return true;
    const ext = extensionOf(pathOrName);
    return !!ext && IMAGE_EXTS.has(ext);
  }

  function classifyAttachmentKind(pathOrName, mimeType) {
    const mime = String(mimeType || '').trim().toLowerCase();
    const ext = extensionOf(pathOrName);
    if (mime.startsWith('image/') || IMAGE_EXTS.has(ext)) return 'image';
    if (mime.startsWith('video/') || VIDEO_EXTS.has(ext)) return 'video';
    if (mime.startsWith('audio/') || AUDIO_EXTS.has(ext)) return 'audio';
    if (mime === 'application/pdf' || PDF_EXTS.has(ext)) return 'pdf';
    if (mime.startsWith('text/') || mime === 'application/json' || mime === 'application/xml' || TEXT_EXTS.has(ext)) {
      return 'text';
    }
    return 'file';
  }

  function fileIconFor(pathOrName, mimeType) {
    const kind = classifyAttachmentKind(pathOrName, mimeType);
    if (kind === 'image') return '🖼';
    if (kind === 'video') return '🎬';
    if (kind === 'audio') return '🎵';
    if (kind === 'pdf') return '📕';
    if (kind === 'text') return '📄';
    const ext = extensionOf(pathOrName);
    if (['zip', 'tar', 'gz', 'tgz', '7z', 'rar'].includes(ext)) return '🗜';
    if (['xls', 'xlsx', 'numbers'].includes(ext)) return '📊';
    if (['doc', 'docx', 'pages'].includes(ext)) return '📝';
    if (['ppt', 'pptx', 'key'].includes(ext)) return '📽';
    return '📎';
  }

  function extractDownloadPathFromUrl(rawUrl) {
    const trimmed = String(rawUrl || '').trim();
    if (!trimmed) return null;
    try {
      const parsed = new URL(trimmed, 'http://multicc.local');
      if (parsed.pathname !== '/api/download' && !parsed.pathname.endsWith('/api/download')) {
        return null;
      }
      const p = (parsed.searchParams.get('path') || '').trim();
      return p || null;
    } catch (_) {
      return null;
    }
  }

  function normalizeLocalPath(raw) {
    let target = String(raw || '').trim();
    if (!target) return null;
    if (target.startsWith('<') && target.endsWith('>') && target.length > 2) {
      target = target.slice(1, -1).trim();
    }
    const fromDownload = extractDownloadPathFromUrl(target);
    if (fromDownload) return fromDownload;

    if (target.startsWith('file://')) {
      let rest = target.slice('file://'.length);
      if (/^\/[A-Za-z]:[\\/]/.test(rest)) rest = rest.slice(1);
      try { rest = decodeURI(rest); } catch (_) { /* keep literal */ }
      return rest || null;
    }

    if (UNIX_ABS_PREFIX_RE.test(target) || WINDOWS_ABS_PREFIX_RE.test(target)) {
      return target;
    }
    return null;
  }

  function isUploadedTempFile(filePath) {
    return UPLOADED_TEMP_BASENAME_RE.test(basenameOf(filePath));
  }

  function resolveCandidate(rawTarget, inAttachmentContext) {
    const downloadPath = extractDownloadPathFromUrl(rawTarget);
    const resolvedPath = downloadPath || normalizeLocalPath(rawTarget);
    if (!resolvedPath) return null;

    const isImage = isImageAttachmentPath(resolvedPath);
    if (!isImage && !inAttachmentContext && !isUploadedTempFile(resolvedPath)) {
      return null;
    }

    return {
      kind: isImage ? 'image' : 'file',
      path: resolvedPath,
      displayName: basenameOf(resolvedPath),
      remoteUrl: downloadPath ? rawTarget : null,
    };
  }

  function hasCleanLeadingBoundary(text, start, token) {
    if (start === 0) return true;
    const prev = text[start - 1];
    if (BOUNDARY_CHAR_RE.test(prev)) return true;

    let i = start - 1;
    while (i > 0 && !BOUNDARY_CHAR_RE.test(text[i - 1])) i--;
    const prefix = text.slice(i, start);
    if (ATTACHMENT_PREFIX_BEFORE_PATH_RE.test(prefix)) return true;
    if (token.startsWith('file://')) return false;
    return false;
  }

  function expandWrappingQuotes(text, start, end) {
    if (start > 0 && end < text.length) {
      const before = text[start - 1];
      const after = text[end];
      if ((before === '`' && after === '`')
          || (before === '"' && after === '"')
          || (before === "'" && after === "'")) {
        return { start: start - 1, end: end + 1 };
      }
    }
    return { start, end };
  }

  function stripMatchingWrappers(token) {
    let t = String(token || '').trim();
    if (t.length >= 2) {
      const first = t[0];
      const last = t[t.length - 1];
      if ((first === '`' && last === '`')
          || (first === '"' && last === '"')
          || (first === "'" && last === "'")
          || (first === '<' && last === '>')) {
        t = t.slice(1, -1);
      }
    }
    return t.replace(TRAILING_PUNCT_RE, '');
  }

  function computeLines(text) {
    const lines = [];
    let lineStart = 0;
    for (let i = 0; i < text.length; i++) {
      if (text.charCodeAt(i) === 0x0a) {
        const lineEnd = (i > lineStart && text.charCodeAt(i - 1) === 0x0d) ? i - 1 : i;
        lines.push({ start: lineStart, end: lineEnd });
        lineStart = i + 1;
      }
    }
    lines.push({ start: lineStart, end: text.length });
    return lines;
  }

  function lineIndexAt(lines, offset) {
    let lo = 0;
    let hi = lines.length - 1;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      const line = lines[mid];
      if (offset < line.start) hi = mid - 1;
      else if (offset > line.end) lo = mid + 1;
      else return mid;
    }
    return Math.max(0, Math.min(lo, lines.length - 1));
  }

  function spansOverlap(a, start, end) {
    return a.start < end && start < a.end;
  }

  function buildCleanedText(rawContent, matches, lines) {
    const matchesByLine = new Map();
    for (const m of matches) {
      const idx = lineIndexAt(lines, m.tokenStart);
      if (!matchesByLine.has(idx)) matchesByLine.set(idx, []);
      matchesByLine.get(idx).push(m);
    }

    const outLines = [];
    for (let i = 0; i < lines.length; i++) {
      const span = lines[i];
      const lineMatches = matchesByLine.get(i);
      const originalLine = rawContent.slice(span.start, span.end);

      if (!lineMatches || !lineMatches.length) {
        if (EMPTY_ATTACHMENT_LINE_RE.test(originalLine) && matchesByLine.has(i + 1)) {
          continue;
        }
        outLines.push(originalLine);
        continue;
      }

      lineMatches.sort((a, b) => a.removeStart - b.removeStart);
      let buf = '';
      let cursor = span.start;
      for (const m of lineMatches) {
        const s = Math.max(span.start, Math.min(m.removeStart, span.end));
        const e = Math.max(span.start, Math.min(m.removeEnd, span.end));
        if (s > cursor) buf += rawContent.slice(cursor, s);
        if (e > cursor) cursor = e;
      }
      if (cursor < span.end) buf += rawContent.slice(cursor, span.end);

      const cleanedLine = buf.replace(/[ \t]{2,}/g, ' ').trim();
      if (!cleanedLine || EMPTY_ATTACHMENT_LINE_RE.test(cleanedLine)) continue;
      outLines.push(cleanedLine);
    }

    return outLines.join('\n').replace(/\n{3,}/g, '\n\n').trim();
  }

  function parseUserMessageMedia(rawContent) {
    const text = typeof rawContent === 'string' ? rawContent : String(rawContent == null ? '' : rawContent);
    if (!text) return { displayText: text, media: [] };

    const protectedSpans = [];
    ANNOTATION_BLOCK_RE.lastIndex = 0;
    let m;
    while ((m = ANNOTATION_BLOCK_RE.exec(text)) !== null) {
      protectedSpans.push({ start: m.index, end: m.index + m[0].length });
    }

    const consumedSpans = [];
    const matches = [];

    function isBlocked(start, end) {
      for (const s of protectedSpans) { if (spansOverlap(s, start, end)) return true; }
      for (const s of consumedSpans) { if (spansOverlap(s, start, end)) return true; }
      return false;
    }

    const lines = computeLines(text);

    function inAttachmentLine(offset) {
      const idx = lineIndexAt(lines, offset);
      const line = text.slice(lines[idx].start, lines[idx].end);
      if (ATTACHMENT_LINE_PREFIX_RE.test(line)) return true;
      if (idx > 0) {
        const prevLine = text.slice(lines[idx - 1].start, lines[idx - 1].end);
        if (EMPTY_ATTACHMENT_LINE_RE.test(prevLine)) {
          const trimmed = line.trim();
          if (trimmed) {
            const tokens = trimmed.split(/\s+/);
            if (tokens.every(tok => normalizeLocalPath(stripMatchingWrappers(tok)) != null)) {
              return true;
            }
          }
        }
      }
      return false;
    }

    // 1. Markdown images and links
    MARKDOWN_LINK_RE.lastIndex = 0;
    while ((m = MARKDOWN_LINK_RE.exec(text)) !== null) {
      const start = m.index;
      const end = start + m[0].length;
      if (isBlocked(start, end)) continue;
      const target = String(m[3] || m[4] || '').trim();
      if (!target) continue;
      const resolved = resolveCandidate(target, inAttachmentLine(start));
      if (!resolved) continue;
      consumedSpans.push({ start, end });
      matches.push({ removeStart: start, removeEnd: end, tokenStart: start, ref: resolved });
    }

    // 2. Direct /api/download?path=... URLs
    DOWNLOAD_URL_RE.lastIndex = 0;
    while ((m = DOWNLOAD_URL_RE.exec(text)) !== null) {
      const start = m.index;
      const trimmedToken = m[0].replace(TRAILING_PUNCT_RE, '');
      if (!trimmedToken) continue;
      const end = start + trimmedToken.length;
      if (isBlocked(start, end)) continue;
      const resolved = resolveCandidate(trimmedToken, inAttachmentLine(start));
      if (!resolved) continue;
      const removeSpan = expandWrappingQuotes(text, start, end);
      consumedSpans.push(removeSpan);
      matches.push({ removeStart: removeSpan.start, removeEnd: removeSpan.end, tokenStart: start, ref: resolved });
    }

    // 3. Bare local filesystem paths
    BARE_LOCAL_PATH_RE.lastIndex = 0;
    while ((m = BARE_LOCAL_PATH_RE.exec(text)) !== null) {
      const start = m.index;
      const trimmedToken = m[0].replace(TRAILING_PUNCT_RE, '');
      if (!trimmedToken) continue;
      const end = start + trimmedToken.length;
      if (isBlocked(start, end)) continue;
      if (!hasCleanLeadingBoundary(text, start, trimmedToken)) continue;
      const resolved = resolveCandidate(trimmedToken, inAttachmentLine(start));
      if (!resolved) continue;
      const removeSpan = expandWrappingQuotes(text, start, end);
      consumedSpans.push(removeSpan);
      matches.push({ removeStart: removeSpan.start, removeEnd: removeSpan.end, tokenStart: start, ref: resolved });
    }

    if (!matches.length) return { displayText: text, media: [] };

    matches.sort((a, b) => a.tokenStart - b.tokenStart);
    const seen = new Set();
    const media = [];
    for (const item of matches) {
      if (!seen.has(item.ref.path)) {
        seen.add(item.ref.path);
        media.push(item.ref);
      }
    }

    return {
      displayText: buildCleanedText(text, matches, lines),
      media,
    };
  }

  function buildDownloadUrl(filePath, options) {
    const opts = options || {};
    const p = String(filePath || '').trim();
    if (!p) return '';
    const raw = '/api/download?path=' + encodeURIComponent(p) + (opts.inline ? '&inline=1' : '');
    const withTok = typeof opts.withToken === 'function' ? opts.withToken(raw) : raw;
    const scope = opts.machineScope || (typeof window !== 'undefined' && window.MultiCCMachineScope);
    return scope && typeof scope.http === 'function' ? scope.http(withTok) : withTok;
  }

  return Object.freeze({
    parseUserMessageMedia,
    extractDownloadPathFromUrl,
    isImageAttachmentPath,
    classifyAttachmentKind,
    fileIconFor,
    buildDownloadUrl,
    basenameOf,
    extensionOf,
  });
});
