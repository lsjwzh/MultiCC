'use strict';

const { STATUS_CODES } = require('node:http');
const { getNative } = require('./binding');

function createApkInfoHandler(deps) {
  return async function apkInfoHandler(req, res, next) {
    try { res.json(await getNative().releaseAssetApkInfo(deps)); }
    catch (error) { next(error); }
  };
}
function createIosOtaInfoHandler(deps) { return getNative().releaseAssetIosHandler(deps); }
const assetPorts = { createApkInfoHandler, createIosOtaInfoHandler,
  createIosUdid: () => require('./binding').iosUdid.createIosUdid() };
function mountSystemHostRoutes(app, deps) { getNative().releaseAssetMount(app, deps, assetPorts, false); }
function mountApkDownload(app, deps) { getNative().releaseAssetMount(app, deps, assetPorts, true); }

function createCaptureApp(handlers) {
  const record = method => (path, ...args) => {
    handlers.set(`${method} ${path}`, args[args.length - 1]);
  };
  return {
    get: record('GET'),
    put: record('PUT'),
    post: record('POST'),
    patch: record('PATCH'),
    delete: record('DELETE'),
    use() {},
  };
}

module.exports = { statusCodes: STATUS_CODES, ...assetPorts, mountSystemHostRoutes, mountApkDownload, createCaptureApp };
