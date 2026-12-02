'use strict';
const api = require('./binding').serverRestart;
if (require.main === module && process.argv[2] === '--request') api.runCliRequest();
module.exports = api;
