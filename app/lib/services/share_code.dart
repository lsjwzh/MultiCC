import 'dart:convert';
import 'dart:math';

/// 分享码前缀。出借方生成时就把「怎么连」写进前缀，接收方不需要二次猜测：
/// `mcrelay1.` 是借道线路（反代或远程 CLI），`mcssh1.` 是反重力 agy 的
/// SSH 借用账号（一次性私钥随码下发）。
const String relayShareCodePrefix = 'mcrelay1.';
const String sshShareCodePrefix = 'mcssh1.';

/// 生成单次借道分享专用凭据（与网页端 `manage-provider-relay.js` 的
/// `_newRelayCredential()` 同口径：`relay_` + 48 位十六进制，54 个无空格 ASCII 字符，
/// 满足服务端 8–128 位凭据校验）。
String generateRelayCredential() {
  final rng = Random.secure();
  final buf = StringBuffer('relay_');
  for (var i = 0; i < 24; i++) {
    buf.write(rng.nextInt(256).toRadixString(16).padLeft(2, '0'));
  }
  return buf.toString();
}

/// 候选外部访问地址条目（对应网页端 `public/base-url-options.js`）。
class RelayBaseUrlOption {
  const RelayBaseUrlOption({
    required this.url,
    required this.origin,
    required this.label,
    required this.scope,
  });

  final String url;
  final String origin;
  final String label;

  /// `'public'`、`'lan'` 或 `'local'`。
  final String scope;

  String get displayLabel => '$label · $url';
}

/// 判断地址属于本机、局域网还是公网（与 `public/base-url-options.js` 的 `scopeOf` 同口径）。
String classifyBaseUrlScope(String raw) {
  final uri = Uri.tryParse(raw.trim());
  if (uri == null || !uri.hasAuthority) return 'local';
  final host = uri.host.replaceAll(RegExp(r'^\[|\]$'), '').toLowerCase();
  if (host.isEmpty ||
      host == 'localhost' ||
      host.endsWith('.localhost') ||
      host == '::1' ||
      host == '::' ||
      host == '0.0.0.0' ||
      host.startsWith('127.')) {
    return 'local';
  }
  if (host.startsWith('192.168.') ||
      host.startsWith('10.') ||
      host.startsWith('169.254.')) {
    return 'lan';
  }
  if (RegExp(r'^172\.(?:1[6-9]|2\d|3[01])\.').hasMatch(host)) return 'lan';
  if (RegExp(r'^100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.').hasMatch(host) ||
      RegExp(r'^(?:fc|fd)[\da-f]{2}:|^fe[89ab][\da-f]:', caseSensitive: false)
          .hasMatch(host)) {
    return 'lan';
  }
  if (RegExp(r'\.(?:local|lan|internal|home|localdomain)$').hasMatch(host) ||
      (!host.contains('.') && !host.contains(':'))) {
    return 'lan';
  }
  return 'public';
}

/// 规范化候选地址：仅保留不带内嵌账号密码的 http(s) URL。
RelayBaseUrlOption? normalizeRelayBaseUrlOption(String? raw, String label) {
  final url = (raw ?? '').trim().replaceAll(RegExp(r'/+$'), '');
  if (!RegExp(r'^https?://', caseSensitive: false).hasMatch(url)) return null;
  final parsed = Uri.tryParse(url);
  if (parsed == null ||
      (parsed.scheme != 'http' && parsed.scheme != 'https') ||
      parsed.host.isEmpty ||
      parsed.userInfo.isNotEmpty) {
    return null;
  }
  final origin = parsed.origin;
  return RelayBaseUrlOption(
    url: url,
    origin: origin,
    label: label,
    scope: classifyBaseUrlScope(origin),
  );
}

/// 按公网 > 局域网 > 本机顺序选出默认最适合分享的地址。
RelayBaseUrlOption? preferredRelayBaseUrl(List<RelayBaseUrlOption> options) {
  const rank = {'public': 0, 'lan': 1, 'local': 2};
  RelayBaseUrlOption? best;
  for (final item in options) {
    if (best == null || (rank[item.scope] ?? 2) < (rank[best.scope] ?? 2)) {
      best = item;
    }
  }
  return best;
}

/// 针对选中的分享地址给出外部可达性提示文案。
String relayAccessHintForUrl(String? rawUrl) {
  final trimmed = (rawUrl ?? '').trim();
  if (trimmed.isEmpty) {
    return '需要从外网连接本机时，请先在外网穿透里配置可访问的外网地址，并确认接收方能打开。';
  }
  switch (classifyBaseUrlScope(trimmed)) {
    case 'local':
      return '当前地址只有本机能打开。分享给其他设备前，请改选局域网地址或外网穿透地址。';
    case 'lan':
      return '当前地址仅适用于同一内网或已连接的专用网络。分享给外网设备前，请改选外网穿透地址。';
    default:
      return '对方将通过这个地址连接本机，请确认该地址在接收方网络下可访问。';
  }
}

/// 解码后的分享码内容。字段按前缀各有取舍，未使用的保持空。
class ShareCodePayload {
  const ShareCodePayload({
    required this.kind,
    required this.appType,
    this.name = '',
    this.baseUrl = '',
    this.authToken = '',
    this.relayShareId,
    this.mode,
    this.model,
    this.models = const [],
    this.sshTarget = '',
    this.sshPort,
    this.hostAccountId,
    this.identityKey = '',
    this.fileMode = 'mutagen',
  });

  /// `relay` 或 `ssh`。
  final String kind;

  /// `claude` / `codex` / `agy`。
  final String appType;
  final String name;

  // 借道码。
  final String baseUrl;
  final String authToken;
  final String? relayShareId;

  /// `proxy` 或 `cli`；旧版分享码没有这个字段。
  final String? mode;
  final String? model;
  final List<String> models;

  // SSH 借用码。
  final String sshTarget;
  final int? sshPort;
  final String? hostAccountId;
  final String identityKey;

  /// `mutagen` 或 `remote_mcp`。
  final String fileMode;

  bool get isSsh => kind == 'ssh';

  /// 反重力走 `POST /api/agy/accounts/remote`，其余 appType 是普通线路。
  bool get isAgy => appType == 'agy';

  String get modeLabel => isSsh
      ? 'SSH 借用（${fileMode == 'remote_mcp' ? 'remote_mcp' : 'Mutagen 双向同步'}）'
      : mode == 'cli'
          ? '远程 CLI 分享'
          : '反代分享';

  String get modeHint => isSsh
      ? '借用码里带着对方借给你的私钥，会存到本机 0600 文件；连不上对方 SSH 时会导入失败。'
      : mode == 'cli'
          ? '对方免装 Claude / Codex CLI：由出借方运行原装 CLI，文件读写与命令回调到本机真机执行。'
          : '对方本机照常安装 CLI：API 请求经出借方代理转发，只共享这一条 AI 线路。';
}

/// 解析结果，同一时间只有 [payload] 或 [error] 之一。
class ShareCodeResult {
  const ShareCodeResult.ok(ShareCodePayload this.payload) : error = null;
  const ShareCodeResult.fail(String this.error) : payload = null;

  final ShareCodePayload? payload;
  final String? error;
}

/// 按前缀分流。不认识的码交给借道解析器，由它给出「应以 mcrelay1. 开头」。
ShareCodeResult parseShareCode(String raw) {
  final text = raw.trim();
  if (text.startsWith(sshShareCodePrefix)) return _parseSshShareCode(text);
  return _parseRelayShareCode(text);
}

Map<String, dynamic>? _decodePayload(String text, String prefix) {
  final body = text.substring(prefix.length);
  try {
    final bytes = base64Url.decode(base64Url.normalize(body));
    final decoded = jsonDecode(utf8.decode(bytes));
    return decoded is Map<String, dynamic> ? decoded : null;
  } catch (_) {
    return null;
  }
}

ShareCodeResult _parseRelayShareCode(String text) {
  if (!text.startsWith(relayShareCodePrefix)) {
    return const ShareCodeResult.fail('不是有效的跨设备分享码（应以 mcrelay1. 开头）');
  }
  final payload = _decodePayload(text, relayShareCodePrefix);
  if (payload == null) return const ShareCodeResult.fail('分享码无法解码，请检查是否复制完整');
  if (payload['kind'] != 'multicc-relay') {
    return const ShareCodeResult.fail('不是 MultiCC 跨设备分享码');
  }
  final appType = '${payload['appType'] ?? ''}';
  if (appType != 'claude' && appType != 'codex' && appType != 'agy') {
    return const ShareCodeResult.fail('分享码 appType 无效');
  }
  final baseUrl = '${payload['baseUrl'] ?? ''}';
  if (!RegExp(r'^https?://').hasMatch(baseUrl)) {
    return const ShareCodeResult.fail('分享码缺少 baseUrl');
  }
  final authToken = '${payload['authToken'] ?? ''}'.trim();
  if (authToken.isEmpty) return const ShareCodeResult.fail('分享码缺少安全凭据');
  final declared = payload['mode'];
  if (declared != null && declared != 'proxy' && declared != 'cli') {
    return const ShareCodeResult.fail('分享码的分享方式无效');
  }
  // 反重力没有 HTTP 反代，分享方式固定为远程 CLI；其余按码里写明的来，
  // 旧码（没有 mode）按反代导入。
  final mode = appType == 'agy' ? 'cli' : declared as String?;
  final rawModels = payload['models'];
  final models = <String>[];
  final seen = <String>{};
  if (rawModels is List) {
    for (final entry in rawModels) {
      final value = '$entry'.trim();
      if (value.isEmpty || value.length > 256 || !seen.add(value)) continue;
      models.add(value);
    }
  }
  final sharedModel = '${payload['model'] ?? ''}'.trim();
  final model = sharedModel.isNotEmpty && sharedModel.length <= 256
      ? sharedModel
      : (models.isEmpty ? null : models.first);
  if (model != null && !models.contains(model)) models.insert(0, model);
  return ShareCodeResult.ok(ShareCodePayload(
    kind: 'relay',
    appType: appType,
    name: '${payload['name'] ?? ''}',
    baseUrl: baseUrl,
    authToken: authToken,
    relayShareId: payload['relayShareId'] as String?,
    mode: mode,
    model: model,
    models: models.length > 100 ? models.sublist(0, 100) : models,
  ));
}

ShareCodeResult _parseSshShareCode(String text) {
  final payload = _decodePayload(text, sshShareCodePrefix);
  if (payload == null) return const ShareCodeResult.fail('借用码无法解码，请检查是否复制完整');
  if (payload['kind'] != 'multicc-ssh') {
    return const ShareCodeResult.fail('不是 MultiCC SSH 借用码');
  }
  if (payload['appType'] != 'agy') {
    return const ShareCodeResult.fail('SSH 借用码目前只支持反重力 agy');
  }
  final sshTarget = '${payload['sshTarget'] ?? ''}'.trim();
  if (sshTarget.isEmpty) return const ShareCodeResult.fail('借用码缺少 SSH 目标');
  final identityKey = '${payload['identityKey'] ?? ''}';
  if (!identityKey.contains('BEGIN OPENSSH PRIVATE KEY')) {
    return const ShareCodeResult.fail('借用码缺少借用的私钥');
  }
  final declared = payload['fileMode'];
  if (declared != null && declared != 'mutagen' && declared != 'remote_mcp') {
    return const ShareCodeResult.fail('借用码的同步方式无效');
  }
  final port = payload['sshPort'];
  final rawHostAccountId = '${payload['hostAccountId'] ?? ''}'.trim();
  return ShareCodeResult.ok(ShareCodePayload(
    kind: 'ssh',
    appType: 'agy',
    name: '${payload['name'] ?? ''}',
    sshTarget: sshTarget,
    sshPort: port is int && port > 0 && port <= 65535 ? port : null,
    hostAccountId: rawHostAccountId.isEmpty ? null : rawHostAccountId,
    identityKey: identityKey,
    fileMode: (declared as String?) ?? 'mutagen',
  ));
}
