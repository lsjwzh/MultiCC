'use strict';

const { execFileSync } = require('node:child_process');

const workflow = 'rust-kernels.yml';
const requiredJobs = [
  'parity (macos-26)',
  'parity (ubuntu-24.04)',
  'parity (windows-latest)',
  'gateway-tests (macos-26, 1/1)',
  'gateway-tests (ubuntu-24.04, 1/2)',
  'gateway-tests (ubuntu-24.04, 2/2)',
  'gateway-tests (windows-latest, 1/2)',
  'gateway-tests (windows-latest, 2/2)',
];

const allowedEvents = new Set(['workflow_dispatch', 'push']);

function verifiedAttemptPath(run, { repository, branch, commit }) {
  if (!/^[a-f0-9]{40}$/.test(commit) || !repository || !branch) return '';
  if (run?.path !== `.github/workflows/${workflow}` ||
      !allowedEvents.has(run.event) ||
      run.repository?.full_name !== repository ||
      run.head_repository?.full_name !== repository ||
      run.head_branch !== branch ||
      run.head_sha !== commit ||
      run.status !== 'completed' ||
      run.conclusion !== 'success' ||
      !Number.isSafeInteger(run.id) || run.id <= 0 ||
      !Number.isSafeInteger(run.run_attempt) || run.run_attempt <= 0) return '';
  return `${run.id}/attempts/${run.run_attempt}`;
}

function preflightJobsPassed(jobs, attempt) {
  if (!Array.isArray(jobs)) return false;
  const passed = jobs.filter(job => job.run_attempt === attempt &&
    job.status === 'completed' && job.conclusion === 'success');
  const runtime = passed.find(job => job.name === 'node-free-runtime');
  return requiredJobs.every(name => passed.some(job => job.name === name)) &&
    Boolean(runtime?.steps?.some(step => step.name === 'Record default branch dispatch' &&
      step.status === 'completed' && step.conclusion === 'success'));
}

function ghJson(args) {
  return JSON.parse(execFileSync('gh', ['api', ...args], {
    encoding: 'utf8', timeout: 15_000, stdio: ['ignore', 'pipe', 'pipe'],
  }));
}

function lookup({ repository, branch, commit }) {
  if (!repository || !branch || !/^[a-f0-9]{40}$/.test(commit)) return '';
  const { workflow_runs: runs } = ghJson([
    '--method', 'GET', `repos/${repository}/actions/workflows/${workflow}/runs`,
    '-f', `branch=${branch}`, '-f', `head_sha=${commit}`, '-F', 'per_page=10',
  ]);
  for (const run of runs || []) {
    const attemptPath = verifiedAttemptPath(run, { repository, branch, commit });
    if (!attemptPath) continue;
    const { jobs } = ghJson([`repos/${repository}/actions/runs/${attemptPath}/jobs?per_page=100`]);
    if (preflightJobsPassed(jobs, run.run_attempt)) return attemptPath;
  }
  return '';
}

if (require.main === module) {
  try {
    process.stdout.write(lookup({
      repository: process.env.GITHUB_REPOSITORY,
      branch: process.env.DEFAULT_BRANCH,
      commit: process.env.GITHUB_SHA,
    }));
  } catch {
    process.exitCode = 1;
  }
}

module.exports = { verifiedAttemptPath, preflightJobsPassed };
