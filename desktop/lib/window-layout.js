'use strict';

const path = require('node:path');
const { fileURLToPath, pathToFileURL } = require('node:url');

// Use native filename/URL conversion for drive letters, UNC shares and names
// containing literal '#', '%' or spaces. Query parameters carry only UI state.
function shellPages(assets, windows = process.platform === 'win32') {
  const paths = windows ? path.win32 : path.posix;
  const files = ['splash.html', 'error.html'].map(file => paths.join(assets, file));
  function url(file, params) {
    const page = pathToFileURL(file, { windows });
    page.search = new URLSearchParams(params).toString();
    return page.href;
  }
  return {
    splash: params => url(files[0], params),
    error: params => url(files[1], params),
    allows(page) {
      try {
        const file = fileURLToPath(page, { windows });
        return files.some(allowed => paths.relative(allowed, file) === '');
      } catch (_) { return false; }
    },
  };
}

function withinDirectory(root, target, paths = path) {
  if (typeof target !== 'string' || !paths.isAbsolute(target)) return false;
  const relative = paths.relative(root, target);
  return !paths.isAbsolute(relative) && relative !== '..' && !relative.startsWith('..' + paths.sep);
}

// Electron reports the usable area in device-independent pixels, after
// taskbar placement and display scaling. A 1080p panel can be only 960 DIP wide.
function windowSize(area) {
  return {
    width: Math.min(1440, area.width),
    height: Math.min(900, area.height),
    minWidth: Math.min(980, area.width),
    minHeight: Math.min(620, area.height),
  };
}

function fitBounds(bounds, area) {
  const width = Math.min(bounds.width, area.width);
  const height = Math.min(bounds.height, area.height);
  return {
    x: Math.max(area.x, Math.min(bounds.x, area.x + area.width - width)),
    y: Math.max(area.y, Math.min(bounds.y, area.y + area.height - height)),
    width, height,
  };
}

module.exports = { shellPages, withinDirectory, windowSize, fitBounds };
