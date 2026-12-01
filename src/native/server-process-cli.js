'use strict';
// Executable compatibility port only: Rust owns argument policy, inspection and stop.
// Remove when source/standalone launchers invoke a native process-manager entry directly.
require('./binding').serverProcesses.runCli(process.argv.slice(2)).then(result => {
  if (result.stdout) process.stdout.write(result.stdout);
  if (result.stderr) process.stderr.write(result.stderr);
  process.exitCode = result.exitCode;
}, error => {
  process.stderr.write(`${error.message}\n`);
  process.exitCode = 1;
});
