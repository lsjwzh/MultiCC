import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:http/http.dart' as http;

import 'settings_service.dart';
import 'share_code.dart';

final RegExp _agyAccountIdPattern = RegExp(r'^[a-f0-9]{16}$');

/// 单条 Antigravity (`agy`) 账号记录（含本机隔离 HOME 账号与远程 SSH / 借道共享账号）。
class AgyAccount {
  const AgyAccount({
    required this.id,
    required this.kind,
    required this.label,
    this.email,
    this.source,
    this.loggedIn = false,
    this.expiresAt,
    this.active = false,
    this.transport,
    this.sshTarget,
    this.relayBaseUrl,
    this.fileMode,
    this.hostAccountId,
    this.hostAccountLabel,
  });

  factory AgyAccount.fromJson(Map<String, dynamic> json) {
    final remote = json['remote'];
    final remoteMap = remote is Map ? remote : null;
    final rawExpires = json['expiresAt'];
    return AgyAccount(
      id: (json['id'] ?? '').toString().trim(),
      kind: (json['kind'] ?? 'local').toString(),
      label: (json['label'] ?? '').toString().trim(),
      email: _nonEmpty(json['email']),
      source: _nonEmpty(json['source']),
      loggedIn: json['loggedIn'] == true,
      expiresAt: rawExpires is num ? rawExpires.toInt() : int.tryParse('${rawExpires ?? ''}'),
      active: json['active'] == true,
      transport: _nonEmpty(remoteMap?['transport']),
      sshTarget: _nonEmpty(remoteMap?['sshTarget']),
      relayBaseUrl: _nonEmpty(remoteMap?['relayBaseUrl']),
      fileMode: _nonEmpty(remoteMap?['fileMode']),
      hostAccountId: _nonEmpty(remoteMap?['hostAccountId']),
      hostAccountLabel: _nonEmpty(remoteMap?['hostAccountLabel']),
    );
  }

  final String id;
  final String kind;
  final String label;
  final String? email;
  final String? source;
  final bool loggedIn;
  final int? expiresAt;
  final bool active;
  final String? transport;
  final String? sshTarget;
  final String? relayBaseUrl;
  final String? fileMode;
  final String? hostAccountId;
  final String? hostAccountLabel;

  bool get isRemote => kind == 'remote';
  bool get isRelay => isRemote && transport == 'relay';

  String get shortId => id.length >= 6 ? id.substring(0, 6) : id;

  String get displayName {
    if (label.isNotEmpty) return label;
    if (email != null && email!.isNotEmpty) return email!;
    return '反重力账号 $shortId';
  }

  String get optionLabel {
    final base = label.isNotEmpty ? label : '反重力账号 $shortId';
    final status = loggedIn ? (email ?? '已登录') : '未登录';
    if (isRemote &&
        !base.contains('借用') &&
        !base.contains('借道') &&
        !base.contains('共享')) {
      final tag = transport == 'ssh' ? 'SSH 借用' : '远程共享';
      return '$base · $tag · $status';
    }
    return '$base · $status';
  }
}

/// `GET /api/agy/accounts` 返回的完整快照。
class AgyAccountsSnapshot {
  const AgyAccountsSnapshot({
    this.accounts = const [],
    this.activeId,
    this.createdId,
    this.localLoggedIn = false,
    this.localDisabled = false,
    this.localEmail,
    this.localCredential,
    this.cliInstalled = true,
    this.installCommand = 'curl -fsSL https://antigravity.google/cli/install.sh | bash',
  });

  factory AgyAccountsSnapshot.fromJson(Map<String, dynamic> json) {
    final rawList = json['accounts'];
    final accounts = <AgyAccount>[];
    if (rawList is List) {
      for (final item in rawList) {
        if (item is! Map) continue;
        final parsed = AgyAccount.fromJson(item.cast<String, dynamic>());
        if (_agyAccountIdPattern.hasMatch(parsed.id)) {
          accounts.add(parsed);
        }
      }
    }
    final local = json['local'] is Map ? json['local'] as Map : null;
    final cli = json['cli'] is Map ? json['cli'] as Map : null;
    final created = json['created'] is Map ? json['created'] as Map : null;
    return AgyAccountsSnapshot(
      accounts: accounts,
      activeId: _nonEmpty(json['active']),
      createdId: _nonEmpty(created?['id']),
      localLoggedIn: local?['loggedIn'] == true,
      localDisabled: local?['disabled'] == true,
      localEmail: _nonEmpty(local?['email']),
      localCredential: _nonEmpty(local?['credential']),
      cliInstalled: cli?['installed'] != false,
      installCommand: _nonEmpty(cli?['installCommand']) ??
          'curl -fsSL https://antigravity.google/cli/install.sh | bash',
    );
  }

  final List<AgyAccount> accounts;
  final String? activeId;

  /// 本次写操作（create / import）新建账号的 id；读取时为空。
  final String? createdId;
  final bool localLoggedIn;
  final bool localDisabled;
  bool get requiresAccount => localDisabled && findById(activeId) == null;
  final String? localEmail;

  /// `oauth_creds` / `verified` / `keychain`；`keychain` 只在本机可用，不能跨设备分享。
  final String? localCredential;
  final bool cliInstalled;
  final String installCommand;

  AgyAccount? findById(String? id) {
    if (id == null || id.isEmpty) return null;
    for (final account in accounts) {
      if (account.id == id) return account;
    }
    return null;
  }

  /// 默认选项文案（对齐 Web `run-config-controls.js` 的 `defaultOptionLabel`）。
  String get defaultOptionLabel {
    if (requiresAccount) return '本机登录已禁用，请选择其他账号';
    if (activeId != null && activeId!.isNotEmpty) {
      final activeAccount = findById(activeId);
      final name = activeAccount?.displayName ??
          (activeId!.length >= 6 ? activeId!.substring(0, 6) : activeId!);
      return '跟随全局默认（$name）';
    }
    if (localLoggedIn && localEmail != null && localEmail!.isNotEmpty) {
      return '本机 agy 登录（$localEmail）';
    }
    return '本机 agy 登录（默认）';
  }

  /// 胶囊 / 摘要短文案。
  String chipLabelFor(String? accountId) {
    final picked = findById(accountId);
    if (picked != null) return picked.displayName;
    if (accountId != null && accountId.isNotEmpty) {
      return '账号 ${accountId.length >= 6 ? accountId.substring(0, 6) : accountId}';
    }
    final active = findById(activeId);
    if (active != null) return active.displayName;
    if (localLoggedIn && localEmail != null && localEmail!.isNotEmpty) {
      return localEmail!;
    }
    return '本机默认';
  }
}

String? _nonEmpty(Object? value) {
  if (value == null) return null;
  final s = value.toString().trim();
  return s.isEmpty ? null : s;
}

/// Antigravity 账号目录与全局默认管理服务（自动适配多电脑代理 URL）。
class AgyAccountsService {
  AgyAccountsService({required this.settings, this.httpClient});

  final SettingsService settings;
  final http.Client? httpClient;

  static final Map<String, AgyAccountsSnapshot> _cache = {};

  String _endpoint([String suffix = '']) =>
      settings.buildHttpUrl('/api/agy/accounts$suffix');

  Map<String, String> get _headers => <String, String>{
    'Content-Type': 'application/json',
    if (settings.token.isNotEmpty) 'X-Access-Token': settings.token,
  };

  static AgyAccountsSnapshot? cachedFor(SettingsService? settings) {
    if (settings == null) return null;
    return _cache[settings.buildHttpUrl('/api/agy/accounts')];
  }

  @visibleForTesting
  static void clearCache() => _cache.clear();

  Future<AgyAccountsSnapshot> load({bool force = false}) async {
    final key = _endpoint();
    if (!force && _cache.containsKey(key)) {
      return _cache[key]!;
    }
    final res = await _send('GET', '/api/agy/accounts');
    if (res.statusCode >= 400) {
      throw Exception(_parseError(res));
    }
    final body = (jsonDecode(utf8.decode(res.bodyBytes)) as Map)
        .cast<String, dynamic>();
    final snapshot = AgyAccountsSnapshot.fromJson(body);
    _cache[key] = snapshot;
    return snapshot;
  }

  Future<AgyAccountsSnapshot> _snapshotOrReload(http.Response res) async {
    final map = (jsonDecode(utf8.decode(res.bodyBytes)) as Map)
        .cast<String, dynamic>();
    if (map['accounts'] is! List) {
      return load(force: true);
    }
    final snapshot = AgyAccountsSnapshot.fromJson(map);
    _cache[_endpoint()] = snapshot;
    return snapshot;
  }

  Future<AgyAccountsSnapshot> activate(String accountId) async {
    final res = await _send(
      'POST',
      '/api/agy/accounts/${Uri.encodeComponent(accountId)}/activate',
      body: '{}',
    );
    if (res.statusCode >= 400) throw Exception(_parseError(res));
    return _snapshotOrReload(res);
  }

  Future<AgyAccountsSnapshot> deactivate() async {
    final res = await _send('POST', '/api/agy/accounts/deactivate', body: '{}');
    if (res.statusCode >= 400) throw Exception(_parseError(res));
    return _snapshotOrReload(res);
  }

  /// 把本机登录导入为独立账号。[source] 记录用途：`share-local`（分享时自动建）
  /// 或 `import-local`（用户主动使用本机已登录的 agy）。
  Future<AgyAccountsSnapshot> importLocal({
    String label = '',
    String source = 'import',
  }) async {
    final res = await _send(
      'POST',
      '/api/agy/accounts/import',
      body: jsonEncode({'label': label, 'source': source}),
    );
    if (res.statusCode >= 400) throw Exception(_parseError(res));
    return _snapshotOrReload(res);
  }

  /// 新建本地账号（登录自己的账号第一步），返回快照与 `created`。
  Future<AgyAccountsSnapshot> createAccount({String label = ''}) async {
    final res = await _send(
      'POST',
      '/api/agy/accounts',
      body: jsonEncode({'label': label}),
    );
    if (res.statusCode >= 400) throw Exception(_parseError(res));
    return _snapshotOrReload(res);
  }

  /// 启动网页授权登录，返回 `{oauthUrl, ...}`（可能等待数十秒直到 agy 给出链接）。
  Future<Map<String, dynamic>> startRemoteLogin(String accountId) async {
    final res = await _send(
      'POST',
      '/api/agy/accounts/${Uri.encodeComponent(accountId)}/remote-login',
      body: '{}',
      timeout: const Duration(seconds: 90),
    );
    if (res.statusCode >= 400) throw Exception(_parseError(res));
    return _jsonMap(res);
  }

  /// 把浏览器最后的回调地址交回服务端，完成 PKCE 交换。
  Future<Map<String, dynamic>> submitRemoteLogin(String accountId, String callback) async {
    final res = await _send(
      'POST',
      '/api/agy/accounts/${Uri.encodeComponent(accountId)}/remote-login-callback',
      body: jsonEncode({'callback': callback}),
    );
    if (res.statusCode >= 400) throw Exception(_parseError(res));
    return _jsonMap(res);
  }

  Future<Map<String, dynamic>> remoteLoginStatus(String accountId) async {
    final res = await _send(
      'GET',
      '/api/agy/accounts/${Uri.encodeComponent(accountId)}/remote-login-status',
    );
    if (res.statusCode >= 400) throw Exception(_parseError(res));
    return _jsonMap(res);
  }

  /// 生成 Remote MCP（借道）分享码，返回 `{code, baseUrl, share}`。
  /// 服务端强制要求 8–128 位无空格 ASCII `token`，默认按网页端同口径自动生成。
  Future<Map<String, dynamic>> relayShare(
    String accountId, {
    required String publicBaseUrl,
    String label = '',
    String? token,
  }) async {
    final trimmedToken = (token ?? '').trim();
    final credential = trimmedToken.isEmpty ? generateRelayCredential() : trimmedToken;
    final res = await _send(
      'POST',
      '/api/agy/accounts/${Uri.encodeComponent(accountId)}/relay-share',
      body: jsonEncode({
        'publicBaseUrl': publicBaseUrl,
        'token': credential,
        'label': label,
        'mode': 'cli',
      }),
    );
    if (res.statusCode >= 400) throw Exception(_parseError(res));
    return _jsonMap(res);
  }

  /// 重新取出导入此反重力借道账号时使用的分享码。
  Future<Map<String, dynamic>> getRelayImportCode(String accountId) async {
    final res = await _send(
      'GET',
      '/api/agy/accounts/${Uri.encodeComponent(accountId)}/relay-import-code',
    );
    if (res.statusCode >= 400) throw Exception(_parseError(res));
    return _jsonMap(res);
  }

  Future<Map<String, dynamic>> sshPreflight(String accountId) async {
    final res = await _send(
      'GET',
      '/api/agy/accounts/${Uri.encodeComponent(accountId)}/ssh-share/preflight',
    );
    if (res.statusCode >= 400) throw Exception(_parseError(res));
    return _jsonMap(res);
  }

  /// 撤销一条 SSH 借用记录，并从 Host 的 `~/.ssh/authorized_keys` 移除对应公钥。
  Future<Map<String, dynamic>> revokeSshShare(
    String accountId,
    String shareId,
  ) async {
    final res = await _send(
      'DELETE',
      '/api/agy/accounts/${Uri.encodeComponent(accountId)}/ssh-shares/${Uri.encodeComponent(shareId)}',
    );
    if (res.statusCode >= 400) throw Exception(_parseError(res));
    return _jsonMap(res);
  }

  /// 生成 Mutagen（SSH 借用）分享码，返回 `{code, share, authorizedKeysLine}`。
  Future<Map<String, dynamic>> sshShare(
    String accountId, {
    required String sshTarget,
    int? sshPort,
    String fileMode = 'mutagen',
    String label = '',
    bool install = true,
  }) async {
    final res = await _send(
      'POST',
      '/api/agy/accounts/${Uri.encodeComponent(accountId)}/ssh-share',
      body: jsonEncode({
        'sshTarget': sshTarget,
        if (sshPort != null) 'sshPort': sshPort,
        'fileMode': fileMode,
        'label': label,
        'install': install,
      }),
    );
    if (res.statusCode >= 400) throw Exception(_parseError(res));
    return _jsonMap(res);
  }

  Future<Map<String, dynamic>> testAccount(String accountId) async {
    final res = await _send(
      'POST',
      '/api/agy/accounts/${Uri.encodeComponent(accountId)}/test',
      body: '{}',
      timeout: const Duration(seconds: 30),
    );
    if (res.statusCode >= 400) throw Exception(_parseError(res));
    return (jsonDecode(utf8.decode(res.bodyBytes)) as Map)
        .cast<String, dynamic>();
  }

  Future<AgyAccountsSnapshot> deleteAccount(String accountId) async {
    final res = await _send(
      'DELETE',
      '/api/agy/accounts/${Uri.encodeComponent(accountId)}',
    );
    if (res.statusCode >= 400) throw Exception(_parseError(res));
    return _snapshotOrReload(res);
  }

  Future<http.Response> _send(
    String method,
    String path, {
    String? body,
    Duration timeout = const Duration(seconds: 15),
  }) async {
    final uri = Uri.parse(settings.buildHttpUrl(path));
    final client = httpClient;
    if (client != null) {
      final req = http.Request(method, uri)..headers.addAll(_headers);
      if (body != null) req.body = body;
      final streamed = await client.send(req).timeout(timeout);
      return http.Response.fromStream(streamed);
    }
    return switch (method) {
      'GET' => http.get(uri, headers: _headers).timeout(timeout),
      'POST' => http.post(uri, headers: _headers, body: body).timeout(timeout),
      'DELETE' => http.delete(uri, headers: _headers).timeout(timeout),
      _ => throw UnsupportedError('unsupported HTTP method $method'),
    };
  }

  Map<String, dynamic> _jsonMap(http.Response res) =>
      (jsonDecode(utf8.decode(res.bodyBytes)) as Map).cast<String, dynamic>();

  String _parseError(http.Response res) {
    try {
      final decoded = jsonDecode(utf8.decode(res.bodyBytes));
      if (decoded is Map && decoded['error'] != null) {
        return decoded['error'].toString();
      }
    } catch (_) {}
    return 'HTTP ${res.statusCode}';
  }
}
