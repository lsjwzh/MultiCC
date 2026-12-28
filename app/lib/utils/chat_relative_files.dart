// 与 Web 共用 test/fixtures/chat_relative_files.json 的路径判定用例。
final _bareFile = RegExp(
  r'^(?:README|LICENSE|Makefile|Dockerfile)$|'
  r'^.+\.(?:md|markdown|mdx|txt|log|csv|tsv|json|jsonl|yaml|yml|toml|xml|html|htm|'
  r'css|js|mjs|cjs|ts|tsx|jsx|vue|py|rs|go|dart|java|kt|swift|c|cpp|h|hpp|sh|'
  r'sql|diff|patch|pdf|doc|docx|xls|xlsx|ppt|pptx|zip|tar|gz|7z|rar|png|jpg|jpeg|'
  r'gif|webp|svg|bmp|avif|heic|mp3|wav|m4a|mp4|mov|webm|mkv)$',
  caseSensitive: false,
);
final _serverRoute = RegExp(
  r'^(?:(?:api|artifacts|services|plugins|share)/|'
  r'(?:air|artifacts|chat|events|fleet-share|index|ios-ota|memo|newcomer-demo|'
  r'service-routes|task-entry|test-voice-realtime|wechat)\.html$)',
  caseSensitive: false,
);

/// 以会话实际工作目录为基准。路径格式取决于服务端，不能用手机的文件系统规则。
String? resolveChatRelativeFile(String href, String cwd) {
  final windows = RegExp(r'^[a-zA-Z]:[\\/]').hasMatch(cwd);
  if (!windows && (!cwd.startsWith('/') || cwd.startsWith('//'))) return null;

  var path = href.trim().split(RegExp(r'[?#]')).first;
  if (path.contains(RegExp(r'%(?![0-9a-fA-F]{2})'))) return null;
  try {
    // Dart 的 decodeComponent 要求输入全为 ASCII。只对连续的转义字节解码，
    // 兼容中文与 %20 混写，并保留文件名里的 + 和 %23 所代表的 #。
    path = path.replaceAllMapped(
      RegExp(r'(?:%[0-9a-fA-F]{2})+'),
      (m) => Uri.decodeComponent(m[0]!),
    );
  } on FormatException {
    return null;
  }
  path = path.replaceAll('\\', '/').replaceFirst(RegExp(r':\d+(?::\d+)?$'), '');
  // 拒绝绝对路径、协议和可能被下载接口再次解码成上跳路径的输入。
  if (path.isEmpty ||
      path.startsWith('/') ||
      path.startsWith('~/') ||
      path.endsWith('/') ||
      RegExp(
        r'[:\x00-\x1f\x7f]|%(?:2e|2f|5c|00)',
        caseSensitive: false,
      ).hasMatch(path)) {
    return null;
  }

  final parts = path.split('/');
  if (parts.last == '.' || parts.last == '..') return null;
  if (parts.length == 1 && !_bareFile.hasMatch(path)) return null;
  final segments = <String>[];
  for (final part in parts) {
    if (part == '.' || part.isEmpty) continue;
    if (part == '..') {
      if (segments.isEmpty) return null;
      segments.removeLast();
    } else {
      if (windows && RegExp(r'[. ]$').hasMatch(part)) return null;
      segments.add(part);
    }
  }
  if (_serverRoute.hasMatch(segments.join('/'))) return null;
  final separator = windows ? '\\' : '/';
  final base = windows ? cwd.replaceAll('/', '\\') : cwd;
  return [
    base.replaceFirst(RegExp(r'[\\/]+$'), ''),
    ...segments,
  ].join(separator);
}
