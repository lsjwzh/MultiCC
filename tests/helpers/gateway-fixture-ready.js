'use strict';

const { setTimeout: delay } = require('node:timers/promises');
const { performance } = require('node:perf_hooks');

async function waitForGatewayFixture(child, requestState, logs) {
  // Starting the native gateway also starts its Node backend. Wait for the
  // backend's state response so a listening socket alone cannot pass the test.
  const deadline = performance.now() + 20_000;
  let lastProbe = 'pending';
  while (performance.now() < deadline) {
    if (child.signalCode !== null) {
      throw new Error(`gateway fixture terminated by ${child.signalCode}: ${logs()}`);
    }
    if (child.exitCode !== null) return false;
    try {
      const { status } = await requestState();
      if (status === 200) return true;
      lastProbe = `HTTP ${status}`;
    } catch (error) {
      lastProbe = error.code || error.message;
    }
    await delay(40);
  }
  throw new Error(`gateway fixture startup timed out (${lastProbe}): ${logs()}`);
}

module.exports = { waitForGatewayFixture };
