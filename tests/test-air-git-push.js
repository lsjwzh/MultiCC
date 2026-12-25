'use strict';

const assert = require('assert');
const fs = require('fs');
const path = require('path');
const test = require('node:test');

const root = path.join(__dirname, '..');

test('air.html loads air-git-push assets before air.js', () => {
  const html = fs.readFileSync(path.join(root, 'public', 'air.html'), 'utf8');
  const cssPos = html.indexOf('href="air-git-push.css"');
  const pushPos = html.indexOf('src="air-git-push.js"');
  const credPos = html.indexOf('src="air-git-credentials.js"');
  const airPos = html.indexOf('src="air.js"');
  assert.ok(cssPos > 0, 'air-git-push.css must be linked in air.html');
  assert.ok(pushPos > 0 && pushPos < airPos, 'air-git-push.js must load before air.js');
  assert.ok(credPos > 0 && credPos < airPos, 'air-git-credentials.js must load before air.js');
});

test('air-git-push.js handles multi-host protocols and structured git error codes', () => {
  const src = fs.readFileSync(path.join(root, 'public', 'air-git-push.js'), 'utf8');
  for (const code of [
    'git_auth_required',
    'git_remote_ahead',
    'git_sync_conflict',
    'git_permission_denied',
    'git_repo_not_found',
    'git_network_error',
  ]) {
    assert.ok(src.includes(code), `air-git-push.js must handle ${code}`);
  }
  assert.ok(src.includes('/api/git/credentials'), 'must save credentials via /api/git/credentials');
  assert.ok(src.includes('/push-info'), 'must fetch directory push-info');
  assert.ok(src.includes('/sync'), 'must support remote sync');
  assert.ok(src.includes('/remote'), 'must support binding/creating remote');
  assert.ok(src.includes('httpsEquivalentUrl'), 'must support SSH-to-HTTPS switch');
});

test('air-admin.js and air.js register gitauth settings panel', () => {
  const admin = fs.readFileSync(path.join(root, 'public', 'air-admin.js'), 'utf8');
  const air = fs.readFileSync(path.join(root, 'public', 'air.js'), 'utf8');
  assert.ok(admin.includes("gitauth: { module: 'MultiCCAirGitAuth' }"));
  assert.ok(admin.includes("['secrets', 'gitauth', 'storage']"));
  assert.ok(air.includes('gitauth: [t('));
});

test('air.js does not call undefined directory() helper in git push/paint handlers', () => {
  const air = fs.readFileSync(path.join(root, 'public', 'air.js'), 'utf8');
  assert.equal(/\bdirectory\s*\(\)/.test(air), false, 'air.js must not call undefined directory()');
  assert.ok(
    air.includes('data?.directories?.find(item => item.id === directoryId)?.name'),
    'paintDirectoryGit must resolve directory name from data.directories'
  );
  assert.ok(
    air.includes('data?.directories?.find(item => item.id === dirId)?.name'),
    'openPushRepoDialog must resolve directory name from data.directories'
  );
});
