'use strict';
// CommonJS entry for MULTICC_DETACHED_CLIENT in external Node processes.
// No policy lives here; remove when consumers can load the native API directly.
module.exports = require('./binding').detachedClient;
