'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');

const { EN, dictT, zhT, controllerFixture } = require('./helpers/chat-controller-fixture');
const enT = dictT(EN);

test('error frame localizes bare workspace/air error codes while keeping detailed server messages intact', () => {
  const fixture = controllerFixture({ translate: zhT });
  const generation = fixture.controller.beginGeneration();

  fixture.controller.handleEvent({
    type: 'error',
    code: 'session_workspace_unavailable',
    error: 'air_request_failed',
  }, generation);
  fixture.controller.handleEvent({
    type: 'error',
    code: 'workspace_directory_path_missing',
    error: 'workspace_directory_path_missing',
  }, generation);
  fixture.controller.handleEvent({
    type: 'error',
    code: 'workspace_git_repo_missing',
    error: 'workspace_git_repo_missing',
  }, generation);
  fixture.controller.handleEvent({
    type: 'error',
    code: 'workspace_base_branch_missing',
    error: 'workspace_base_branch_missing',
  }, generation);
  const detailed = '项目「驾驶舱项目」（/Users/demo/app）缺少基准分支「sprint/default」。请恢复原仓库或切换项目目录。';
  fixture.controller.handleEvent({
    type: 'error',
    code: 'workspace_base_branch_missing',
    error: detailed,
  }, generation);

  const systemLines = fixture.calls
    .filter(call => Array.isArray(call) && call[0] === 'system')
    .map(call => call[1]);
  assert.ok(systemLines.includes(`Error: ${zhT('chatErrAirRequestFailed')}`), `got: ${JSON.stringify(systemLines)}`);
  assert.ok(systemLines.includes(`Error: ${zhT('chatErrWorkspaceDirectoryMissing')}`), `got: ${JSON.stringify(systemLines)}`);
  assert.ok(systemLines.includes(`Error: ${zhT('chatErrWorkspaceGitRepoMissing')}`), `got: ${JSON.stringify(systemLines)}`);
  assert.ok(systemLines.includes(`Error: ${zhT('chatErrWorkspaceBaseBranchMissing')}`), `got: ${JSON.stringify(systemLines)}`);
  assert.ok(systemLines.includes(`Error: ${detailed}`), `got: ${JSON.stringify(systemLines)}`);
});

test('error frame localizes bare workspace/air error codes in English locale too', () => {
  const fixture = controllerFixture({ translate: enT });
  const generation = fixture.controller.beginGeneration();

  fixture.controller.handleEvent({
    type: 'error',
    code: 'session_workspace_unavailable',
    error: 'air_request_failed',
  }, generation);

  const systemLines = fixture.calls
    .filter(call => Array.isArray(call) && call[0] === 'system')
    .map(call => call[1]);
  assert.ok(systemLines.includes(`Error: ${enT('chatErrAirRequestFailed')}`), `got: ${JSON.stringify(systemLines)}`);
});
