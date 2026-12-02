'use strict';

// Node owns CommonJS addon loading and diagnostics when no addon can load.
// The public classes preserve V8 prototypes, rest arguments, iterator symbols
// and callback receivers only; sqliteCompatApi owns compatibility behavior.
// Remove these ports when callers no longer require the synchronous JS classes
// and addon installation diagnostics are supplied by the standalone Rust host.
const path = require('node:path');
const DEFAULT_TIMEOUT_MS = 5000;
let native, api;
class SqliteUnavailableError extends Error {
  constructor(cause) {
    super('Rust SQLite 模块不可用；请安装与平台和架构匹配的完整 MultiCC 包，源码运行请先执行 npm run build:rust 并设置 MULTICC_RUST_PREBUILT_DIR。');
    this.code = 'SQLITE_RUNTIME_UNAVAILABLE';
    this.name = 'SqliteUnavailableError';
    if (cause) this.cause = cause;
  }
}
function loadSqliteModule() {
  if (native) return native;
  const root = process.env.MULTICC_RUST_PREBUILT_DIR || path.resolve(__dirname, '../../native/prebuilt');
  const file = process.env.MULTICC_RUST_ADDON || path.join(root, `${process.platform}-${process.arch}`, 'multicc_core.node');
  try {
    const addon = require(file);
    if (addon.protocolVersion?.() !== 1 || typeof addon.RustDatabase !== 'function') throw new Error('rust_sqlite_protocol_mismatch');
    native = addon;
    return native;
  } catch (cause) { throw new SqliteUnavailableError(cause); }
}

function compat() {
  return api ||= loadSqliteModule().sqliteCompatApi({
    RustDatabase: loadSqliteModule().RustDatabase, CompatStatement,
    wrapTransaction: invoke => function (...args) { return invoke(this, args); },
  });
}
class CompatStatement {
  constructor(database, sql) { compat().initStatement(this, database, sql); }
  _query(mode, params) { return compat().statement(this, 'query', mode, params); }
  _rows(result) { return compat().statement(this, 'rows', result); }
  run(...params) { return compat().statement(this, 'run', params); }
  get(...params) { return compat().statement(this, 'get', params); }
  all(...params) { return compat().statement(this, 'all', params); }
  // This legacy iterator materializes results, as before; bulk export needs a
  // separate bounded Rust command rather than this compatibility surface.
  iterate(...params) { return this.all(...params)[Symbol.iterator](); }
  raw(enabled = true) { return compat().statement(this, 'raw', enabled); }
  columns() { return compat().statement(this, 'columns'); }
}
class CompatDatabase {
  constructor(file, options = {}) { compat().initDatabase(this, file, options); }
  _handle() { return compat().database(this, 'handle'); }
  get backend() { return 'rust'; }
  get open() { return compat().database(this, 'open'); }
  get inTransaction() { return compat().database(this, 'inTransaction'); }
  prepare(sql) { return compat().database(this, 'prepare', sql); }
  exec(sql) { return compat().database(this, 'exec', sql); }
  pragma(source, options = {}) { return compat().database(this, 'pragma', source, options); }
  transaction(fn) { return compat().database(this, 'transaction', fn); }
  close() { return compat().database(this, 'close'); }
  unwrap() { return this._handle(); }
}
function databaseConstructor() { return CompatDatabase; }
function normalizeError(error) { return compat().normalizeError(error); }
function isSqliteAvailable() {
  try { const Database = databaseConstructor(); const db = new Database(':memory:'); db.close(); return true; }
  catch (_) { return false; }
}
// Keep diagnostics available when the platform addon itself cannot be loaded.
const RUNTIME_REQUIREMENT = '与当前平台和架构匹配的 Rust SQLite 模块';
function sqliteUnavailableMessage() {
  return 'SQLite 不可用，需要' + RUNTIME_REQUIREMENT
    + '；请安装完整 MultiCC 包，源码运行先执行 npm run build:rust 并配置 MULTICC_RUST_PREBUILT_DIR。';
}
function createSqliteRuntime({ loadDatabase = databaseConstructor, existsSync = require('fs').existsSync } = {}) {
  let api;
  function resolve() {
    try { return api ||= loadSqliteModule().ccSwitchDatabaseApi({ loadDatabase, existsSync }); }
    catch (error) { if (!(error instanceof SqliteUnavailableError)) throw error; }
  }
  function getStatus(file) {
    const runtime = resolve();
    if (runtime) return runtime.getStatus(file);
    const dbPath = String(file || '');
    const dbFound = !!dbPath && existsSync(dbPath);
    return { available: false, dbFound, dbPath, reason: dbFound ? 'native-runtime-unavailable' : 'database-not-found',
      message: dbFound ? sqliteUnavailableMessage() : 'CC-Switch database was not found at ' + dbPath + '.' };
  }
  return { getStatus,
    probe() { return resolve()?.probe() || { available: false, reason: 'native-runtime-unavailable', cause: new SqliteUnavailableError() }; },
    openReadonly(file, options) {
      const runtime = resolve();
      if (runtime) return runtime.openReadonly(file, options);
      const status = getStatus(file);
      throw Object.assign(new Error(status.message), { reason: status.reason,
        code: status.dbFound ? 'SQLITE_NATIVE_RUNTIME_UNAVAILABLE' : 'CC_SWITCH_DB_NOT_FOUND' });
    },
  };
}

module.exports = { createSqliteRuntime, RUNTIME_REQUIREMENT, sqliteUnavailableMessage,
  CompatDatabase, CompatStatement, DEFAULT_TIMEOUT_MS, SqliteUnavailableError,
  databaseConstructor, isSqliteAvailable, loadSqliteModule, normalizeError };
