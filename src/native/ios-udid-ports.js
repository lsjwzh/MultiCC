'use strict';
// Node owns child_process stdin/timeout/maxBuffer and Express IncomingMessage
// parsing. Remove these transport ports when CMS and request streams are handled
// directly by the Rust gateway. Token policy, parsing and rendering live in Rust.
const { execFile } = require('node:child_process');
const express = require('express');
const MAX_BYTES = 64 * 1024;
// Verify CMS content signatures without treating the certificate chain as device
// identity. Bounded stdin/stdout and timeout; no files or device identifiers logged.
function decodeSignedResponse(body) {
  return new Promise((resolve, reject) => {
    const child = execFile('openssl', ['cms', '-verify', '-inform', 'DER', '-noverify', '-binary'],
      { timeout: 5000, maxBuffer: MAX_BYTES, encoding: 'utf8', windowsHide: true },
      (error, stdout) => error ? reject(error) : resolve(stdout));
    child.stdin.on('error', () => {});
    child.stdin.end(body);
  });
}

function rawBody(req, res, next) {
  return express.raw({ type: () => true, limit: MAX_BYTES, inflate: false })(req, res, next);
}
module.exports = { crypto: require('node:crypto'), decodeSignedResponse, rawBody };
