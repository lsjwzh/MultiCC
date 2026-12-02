'use strict';

const binding = require('./binding');

if (require.main === module) {
  binding.routerMcpTransport.runStdio(require('node:readline').createInterface);
} else {
  module.exports = binding.detachedClient;
}
