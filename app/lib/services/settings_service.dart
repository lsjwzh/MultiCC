import 'dart:convert';
import 'dart:math';

import 'package:flutter/foundation.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../utils/dispatch_hint.dart';
import 'ws_ticket_service.dart';

/// 聊天区宽度：铺满可用宽度，还是收在一个最大宽度里。对齐 Web 的
/// `chat-layout.js`（那边是一个 `{limited, maxWidth}` 的 localStorage 对象）。
@immutable
class ChatWidthSetting {
  final bool limited;
  final int max;

  const ChatWidthSetting({required this.limited, required this.max});

  /// App 的历史观感：宽屏收到 980。Web 的默认是「不限制」，这里不跟 ——
  /// 把默认改成铺满会让老用户一升级就发现聊天区变宽，那是另一个决定。
  static const ChatWidthSetting defaults = ChatWidthSetting(
    limited: true,
    max: 980,
  );

  ChatWidthSetting copyWith({bool? limited, int? max}) =>
      ChatWidthSetting(limited: limited ?? this.limited, max: max ?? this.max);

  @override
  bool operator ==(Object other) =>
      other is ChatWidthSetting && other.limited == limited && other.max == max;

  @override
  int get hashCode => Object.hash(limited, max);

  @override
  String toString() => 'ChatWidthSetting(limited: $limited, max: $max)';
}

/// 终端键盘条上的一个自定义按键：点一下把 [text] 原样打进终端（「发送后回车」
/// 时再补一个 CR）。Web 端同款存在 localStorage，这里走 SharedPreferences。
@immutable
class TerminalMacro {
  final String label;
  final String text;
  final bool sendEnter;
  const TerminalMacro({
    required this.label,
    required this.text,
    this.sendEnter = true,
  });

  Map<String, dynamic> toJson() => {
    'label': label,
    'text': text,
    'enter': sendEnter,
  };

  static TerminalMacro? fromJson(dynamic raw) {
    if (raw is! Map) return null;
    final label = (raw['label'] ?? '').toString().trim();
    final text = (raw['text'] ?? '').toString();
    if (label.isEmpty || text.isEmpty) return null;
    return TerminalMacro(
      label: label,
      text: text,
      sendEnter: raw['enter'] is bool ? raw['enter'] as bool : true,
    );
  }

  @override
  bool operator ==(Object other) =>
      other is TerminalMacro &&
      other.label == label &&
      other.text == text &&
      other.sendEnter == sendEnter;

  @override
  int get hashCode => Object.hash(label, text, sendEnter);
}

/// One remembered server connection (URL + its token).
class ServerHistoryEntry {
  final String host;
  final String token;
  const ServerHistoryEntry({required this.host, required this.token});

  Map<String, String> toJson() => {'host': host, 'token': token};

  static ServerHistoryEntry? fromJson(dynamic raw) {
    if (raw is! Map) return null;
    final host = (raw['host'] ?? '').toString();
    if (host.isEmpty) return null;
    return ServerHistoryEntry(
      host: host,
      token: (raw['token'] ?? '').toString(),
    );
  }
}

class SettingsService {
  static const _keyHost = 'multicc_host';
  static const _keyToken = 'multicc_token';
  static const _keySession = 'multicc_session';
  static const _keyCwd = 'multicc_cwd';
  static const _keyDefaultModel = 'multicc_default_model';
  static const _keyNotify = 'multicc_notifications_enabled';
  static const _keyNotifyForceOnMigration =
      'multicc_notifications_force_on_20260629';
  static const _keyKeepAlive = 'multicc_keepalive_enabled';
  static const _keyFontScale = 'multicc_font_scale';
  static const _keyLang = 'multicc_lang';
  static const _keyExperienceMode = 'multicc_experience_mode';
  static const _keyServerHistory = 'multicc_server_history';
  static const _keyChatRuntimePrefix = 'multicc_chat_runtime_';
  static const _keyDispatchModePrefix = 'multicc_dispatch_mode_';

  /// 多选项模式之前的布尔开关；只在还没写过新键时读一次做迁移。
  static const _keyNoDispatchPrefix = 'multicc_no_dispatch_';

  // 聊天区宽度（Web 的 chat-layout.js，`multicc:chat-layout`）。那边默认铺满、
  // 可选限制；App 原先一直是「宽屏限制在 980」，所以这里的默认保持原样 ——
  // 只把那两个数从常量变成可改的设置，不改默认观感。
  static const _keyChatWidthLimited = 'multicc_chat_width_limited';
  static const _keyChatWidthMax = 'multicc_chat_width_max';

  /// 首启配置卡的「暂时跳过」。这一条**故意**不跟 App 的 `multicc_` 前缀走 ——
  /// 它对应的是 Web 那个同名 localStorage 键（见 [airSetupDismissed]）。
  static const _keyAirSetupDismissed = 'air:setup-dismissed';

  /// How many past server connections to remember.
  static const _serverHistoryMax = 10;

  /// 聊天区最大宽度的滑杆范围，与 Web 的 `chat-layout.js` 同值（640–2400）。
  static const int chatWidthMin = 640;
  static const int chatWidthMaxLimit = 2400;

  /// 终端键盘条的自定义按键。条就这么宽，塞不下太多。
  static const int terminalMacroMax = 12;

  static SettingsService? _instance;

  /// Already-initialised singleton, or null before startup completes.
  static SettingsService? get current => _instance;

  late SharedPreferences _prefs;
  final ValueNotifier<int> pushPreferences = ValueNotifier<int>(0);
  String _pushDeviceId = '';
  String _pushBinding = '';
  static String _newPushId() => List.generate(
    24,
    (_) => Random.secure().nextInt(256).toRadixString(16).padLeft(2, '0'),
  ).join();
  String get pushDeviceId => _pushDeviceId;
  String get pushBinding => host.isEmpty ? '' : _pushBinding;
  List<String> get pushDisabledSessions => _prefs
      .getKeys()
      .where(
        (key) =>
            key.startsWith('multicc_notify:') && _prefs.getString(key) == 'off',
      )
      .map((key) => key.substring('multicc_notify:'.length))
      .toList();

  /// Live font scale — MaterialApp listens so changes apply immediately.
  final ValueNotifier<double> fontScale;

  /// Live application language. Values are the catalog ids `zh` and `en`.
  final ValueNotifier<String> language;

  /// New installations start in the task-oriented basic experience. Existing
  /// configured installations migrate to advanced so an upgrade never makes
  /// familiar controls disappear without the user's choice.
  final ValueNotifier<bool> advancedMode;

  /// 聊天区宽度。跟 fontScale / advancedMode 同一套路：值在内存里，改它的那个
  /// 弹窗负责落盘 —— 「聊天宽度」弹窗要能边拖滑杆边看预览，取消时不落盘，所以
  /// 这个 notifier 必须先能脱离 prefs 单独变化。
  final ValueNotifier<ChatWidthSetting> chatWidth;

  SettingsService._({
    ValueNotifier<double>? fontScale,
    ValueNotifier<String>? language,
    ValueNotifier<bool>? advancedMode,
    ValueNotifier<ChatWidthSetting>? chatWidth,
  }) : fontScale = fontScale ?? ValueNotifier<double>(1.0),
       language = language ?? ValueNotifier<String>('zh'),
       advancedMode = advancedMode ?? ValueNotifier<bool>(false),
       chatWidth =
           chatWidth ??
           ValueNotifier<ChatWidthSetting>(ChatWidthSetting.defaults);

  String? _machineId, _machineName, _machineDirectoryId;
  String _machineOrigin = '';
  String? get machineId => _machineId;
  String? get machineName => _machineName;
  String get machineOrigin => _machineOrigin;
  String? get machineDirectoryId => _machineDirectoryId;
  String targetSaveLabel(String label) =>
      isMachineScoped ? '保存到 $machineName' : label;
  /// 机器作用域实例的入口连接来源：不复制 host/token 快照，入口重连（换服务器）
  /// 后旧实例跟着走 —— 它发的 `/api/machines/<id>/proxy/...` 仍然打向入口。
  SettingsService? _entry;
  bool get isMachineScoped => machineId != null;
  /// Pairing may rename a computer or update its origin without changing its
  /// proxy identity or discarding the desktop's session and draft state.
  void updateMachineMetadata(String name, {required String origin}) {
    if (!isMachineScoped) return;
    _machineName = name;
    _machineOrigin = origin;
  }

  String get storageScope =>
      isMachineScoped ? '${Uri.encodeComponent(host)}:$machineId' : '';
  String scopedKey(String key) =>
      isMachineScoped ? 'machine:$storageScope:$key' : key;

  /// Immutable connection target; never changes the app's primary connection.
  SettingsService forMachine(
    String id,
    String name, {
    String? directoryId,
    String origin = '',
  }) {
    if (isMachineScoped ||
        !RegExp(r'^machine_[A-Za-z0-9_-]{1,100}$').hasMatch(id)) {
      throw const FormatException('电脑标识无效');
    }
    // 共享应用级偏好 notifier，避免为机器作用域另建副本导致开关不同步或额外挂监听泄漏。
    final scoped =
        SettingsService._(
            fontScale: fontScale,
            language: language,
            advancedMode: advancedMode,
            chatWidth: chatWidth,
          )
          .._prefs = _prefs
          .._machineId = id
          .._machineName = name
          .._machineOrigin = origin
          .._machineDirectoryId = directoryId
          .._entry = this;
    return scoped;
  }

  static Future<SettingsService> getInstance() async {
    if (_instance == null) {
      _instance = SettingsService._();
      _instance!._prefs = await SharedPreferences.getInstance();
      _instance!._pushDeviceId =
          _instance!._prefs.getString('fcm_device_id') ?? _newPushId();
      _instance!._pushBinding =
          _instance!._prefs.getString('fcm_binding') ?? _newPushId();
      await _instance!._prefs.setString(
        'fcm_device_id',
        _instance!._pushDeviceId,
      );
      await _instance!._prefs.setString('fcm_binding', _instance!._pushBinding);
      if (_instance!._prefs.getBool(_keyNotifyForceOnMigration) != true) {
        await _instance!._prefs.setBool(_keyNotify, true);
        await _instance!._prefs.setBool(_keyNotifyForceOnMigration, true);
      }
      _instance!.fontScale.value =
          _instance!._prefs.getDouble(_keyFontScale) ?? 1.0;
      _instance!.language.value = _instance!._prefs.getString(_keyLang) == 'en'
          ? 'en'
          : 'zh';
      final storedMode = _instance!._prefs.getString(_keyExperienceMode);
      _instance!.advancedMode.value =
          storedMode == 'advanced' ||
          (storedMode == null &&
              (_instance!._prefs.getString(_keyHost) ?? '').trim().isNotEmpty);
      _instance!.chatWidth.value = ChatWidthSetting(
        limited: _instance!._prefs.getBool(_keyChatWidthLimited) ?? true,
        max: _instance!._prefs.getInt(_keyChatWidthMax) ?? 980,
      );
    }
    return _instance!;
  }

  /// 演示模式的连接覆盖：只活在内存里，不落盘 —— 已经配好的真服务器地址不会被
  /// 演示冲掉，App 重启后也回到连接页而不是连一个早已关掉的端口。
  String? _demoHost;
  String? _demoToken;

  bool get isDemo => _demoHost != null;

  void enterDemo({required String host, required String token}) {
    _demoHost = host;
    _demoToken = token;
  }

  void exitDemo() {
    _demoHost = null;
    _demoToken = null;
  }

  String get host =>
      _entry?.host ?? _demoHost ?? _prefs.getString(_keyHost) ?? '';
  String get token =>
      _entry?.token ?? _demoToken ?? _prefs.getString(_keyToken) ?? '';
  String get session => _prefs.getString(scopedKey(_keySession)) ?? '';
  String get cwd => _prefs.getString(scopedKey(_keyCwd)) ?? '';
  String get lang => language.value;

  Future<void> setLanguage(String value) async {
    final normalized = value == 'en' ? 'en' : 'zh';
    if (language.value == normalized) return;
    await _prefs.setString(_keyLang, normalized);
    language.value = normalized;
  }

  Future<void> setAdvancedMode(bool value) async {
    if (advancedMode.value == value &&
        _prefs.getString(_keyExperienceMode) != null) {
      return;
    }
    await _prefs.setString(_keyExperienceMode, value ? 'advanced' : 'basic');
    advancedMode.value = value;
  }

  /// Default Claude model for newly created chats ('' = follow Claude default).
  String get defaultModel =>
      _prefs.getString(scopedKey(_keyDefaultModel)) ?? '';

  /// 首启配置卡被「暂时跳过」了吗。键名跟 Web 的 localStorage 键一字不差
  /// （`air:setup-dismissed`，public/air.js 的 setupDismissed）—— 两边存的是各自
  /// 设备的本地偏好，本来就不会同步，但名字对齐之后「跳过的只是这张卡、不是那项
  /// 配置」这条语义在两端读起来是同一句话（同 [OnboardingStore] 的做法）。
  bool get airSetupDismissed =>
      _prefs.getBool(scopedKey(_keyAirSetupDismissed)) ?? false;

  Future<void> dismissAirSetup() =>
      _prefs.setBool(scopedKey(_keyAirSetupDismissed), true);

  /// Whether local push notifications are shown for turn outcomes.
  bool get notificationsEnabled => _prefs.getBool(_keyNotify) ?? true;

  /// 会话级「任务提醒」开关 —— 对应 Web 聊天页头那颗 `#notify-btn`。
  ///
  /// Web 的实现（public/pwa.js 的 taskNotifyKey / getTaskNotifyEnabled /
  /// setTaskNotifyEnabled）把每个会话的选择存在
  /// `localStorage['multicc_notify:<sessionId>']`，取值 'on' / 'off'，没有记录
  /// 时默认开；会话 id 为空时回落到全局键 `multicc_notify`。App 沿用同一组键名
  /// 和同一个默认值，语义也就一致：关掉的只是这一个会话的提醒，物理上仍开着的
  /// [notificationsEnabled]（设置页那个全局开关）不受影响。
  bool taskNotifyEnabled(String sessionId) {
    final raw = _prefs.getString(_taskNotifyKey(sessionId));
    if (raw == 'on') return true;
    if (raw == 'off') return false;
    return true;
  }

  /// 落盘会话级「任务提醒」开关。Web 点 `#notify-btn` 时只写 localStorage、
  /// 没有任何后端调用（public/chat-notifications.js 的 persistPreference，
  /// 以及 public/client.js:344 那段同名的内联实现），App 也只落本地偏好。
  Future<void> setTaskNotifyEnabled(String sessionId, bool enabled) async {
    await _prefs.setString(_taskNotifyKey(sessionId), enabled ? 'on' : 'off');
    pushPreferences.value++;
  }

  /// 翻这个会话的提醒开关 —— Web 点 `#notify-btn` 就是取反后落盘。
  Future<void> toggleTaskNotify(String sessionId) =>
      setTaskNotifyEnabled(sessionId, !taskNotifyEnabled(sessionId));

  String _taskNotifyKey(String sessionId) => scopedKey(
    sessionId.isEmpty ? 'multicc_notify' : 'multicc_notify:$sessionId',
  );

  /// Whether the Android foreground keep-alive service runs while backgrounded,
  /// holding the chat sockets open (Android only; off by default — it costs an
  /// ongoing notification + battery).
  bool get keepAliveEnabled => _prefs.getBool(_keyKeepAlive) ?? false;

  bool get isConfigured => host.isNotEmpty;

  /// 聊天区是否限制最大宽度（默认限制 —— App 历来如此，不是 Web 那边「默认铺满」）。
  bool get chatWidthLimited => chatWidth.value.limited;

  /// 限制生效时的最大宽度。
  int get chatWidthMax => chatWidth.value.max;

  /// 落盘当前聊天区宽度。弹窗在「保存」时调；预览期间的 notifier 变化不落盘。
  Future<void> saveChatWidth() async {
    await _prefs.setBool(_keyChatWidthLimited, chatWidth.value.limited);
    await _prefs.setInt(_keyChatWidthMax, chatWidth.value.max);
  }

  /// Remembered server connections (most recent first).
  List<ServerHistoryEntry> get serverHistory {
    final raw = _prefs.getString(_keyServerHistory);
    if (raw == null || raw.isEmpty) return [];
    try {
      final list = jsonDecode(raw);
      if (list is! List) return [];
      return list
          .map(ServerHistoryEntry.fromJson)
          .whereType<ServerHistoryEntry>()
          .toList();
    } catch (_) {
      return [];
    }
  }

  /// Record a server connection in history: dedupes by host (case-insensitive,
  /// trailing slash ignored), keeps the latest token, and moves it to the front.
  Future<void> rememberServer(String host, String token) async {
    final h = host.trim();
    if (h.isEmpty) return;
    String norm(String v) =>
        v.trim().replaceAll(RegExp(r'/+$'), '').toLowerCase();
    final key = norm(h);
    final entries = serverHistory.where((e) => norm(e.host) != key).toList()
      ..insert(0, ServerHistoryEntry(host: h, token: token.trim()));
    final trimmed = entries.take(_serverHistoryMax).toList();
    await _prefs.setString(
      _keyServerHistory,
      jsonEncode(trimmed.map((e) => e.toJson()).toList()),
    );
  }

  /// Wipe all remembered server connections (privacy: e.g. shared phone).
  Future<void> clearServerHistory() async {
    await _prefs.remove(_keyServerHistory);
  }

  /// Small per-session cache for server-issued usage limits/balances. Queue,
  /// pending-input and API-error state are deliberately not cached: the server
  /// replays those authoritative states on every chat reconnect.
  Map<String, dynamic>? readChatRuntimeCache(String sessionId) {
    final raw = _prefs.getString(scopedKey('$_keyChatRuntimePrefix$sessionId'));
    if (raw == null || raw.isEmpty) return null;
    try {
      final decoded = jsonDecode(raw);
      return decoded is Map ? Map<String, dynamic>.from(decoded) : null;
    } catch (_) {
      return null;
    }
  }

  Future<void> saveChatRuntimeCache(
    String sessionId,
    Map<String, dynamic> value,
  ) async {
    await _prefs.setString(
      scopedKey('$_keyChatRuntimePrefix$sessionId'),
      jsonEncode(value),
    );
  }

  /// Commander 会话选定的派发方式，按会话记住（web 端存在 localStorage 的
  /// `multicc.dispatchMode.<id>`）。没写过就读一次旧的布尔开关做迁移，
  /// 再没有就是默认的 dispatch_master async。旧 `dispatch_master` 值会在读取时
  /// 兼容为 async；读不回写，免得给没碰过的会话凭空造记录。
  DispatchMode readDispatchMode(String sessionId) {
    if (sessionId.isEmpty) return DispatchMode.defaultMode;
    final stored = _prefs.getString(
      scopedKey('$_keyDispatchModePrefix$sessionId'),
    );
    if (stored != null) return DispatchMode.fromWireName(stored);
    final legacy = _prefs.getBool(scopedKey('$_keyNoDispatchPrefix$sessionId'));
    if (legacy == true) return DispatchMode.none;
    return DispatchMode.defaultMode;
  }

  Future<void> saveDispatchMode(String sessionId, DispatchMode mode) async {
    if (sessionId.isEmpty) return;
    await _prefs.setString(
      scopedKey('$_keyDispatchModePrefix$sessionId'),
      mode.wireName,
    );
  }

  /// 终端键盘条的自定义按键。坏 JSON / 超量都收敛在读取侧，写入侧只存
  /// 已经过对话框校验的条目。
  List<TerminalMacro> readTerminalMacros() {
    final raw = _prefs.getString('multicc_terminal_macros');
    if (raw == null || raw.isEmpty) return const [];
    try {
      final decoded = jsonDecode(raw);
      if (decoded is! List) return const [];
      return decoded
          .map(TerminalMacro.fromJson)
          .whereType<TerminalMacro>()
          .take(terminalMacroMax)
          .toList();
    } catch (_) {
      return const [];
    }
  }

  Future<void> saveTerminalMacros(List<TerminalMacro> macros) async {
    final trimmed = macros.take(terminalMacroMax).toList();
    await _prefs.setString(
      'multicc_terminal_macros',
      trimmed.isEmpty
          ? ''
          : jsonEncode(trimmed.map((m) => m.toJson()).toList()),
    );
  }

  Future<void> save({
    String? host,
    String? token,
    String? session,
    String? cwd,
    String? defaultModel,
    bool? notificationsEnabled,
    bool? keepAliveEnabled,
    double? fontScale,
  }) async {
    if (isMachineScoped && (host != null || token != null)) {
      throw StateError('电脑设置不能更改使用端连接');
    }
    // 演示中改连接 = 先离开演示，后面的比较和落盘都针对真实配置。
    if (host != null || token != null) exitDemo();
    final connectionChanged =
        (host != null && host.trim() != this.host) ||
        (token != null && token.trim() != this.token);
    if (connectionChanged) {
      _pushBinding = _newPushId();
      await _prefs.setString('fcm_binding', _pushBinding);
    }
    if (host != null) await _prefs.setString(_keyHost, host.trim());
    if (token != null) await _prefs.setString(_keyToken, token.trim());
    if (session != null) {
      await _prefs.setString(scopedKey(_keySession), session);
    }
    if (cwd != null) await _prefs.setString(scopedKey(_keyCwd), cwd);
    if (defaultModel != null) {
      await _prefs.setString(scopedKey(_keyDefaultModel), defaultModel);
    }
    if (notificationsEnabled != null) {
      await _prefs.setBool(_keyNotify, notificationsEnabled);
    }
    if (keepAliveEnabled != null) {
      await _prefs.setBool(_keyKeepAlive, keepAliveEnabled);
    }
    if (fontScale != null) {
      await _prefs.setDouble(_keyFontScale, fontScale);
      this.fontScale.value = fontScale;
    }
    if (connectionChanged || notificationsEnabled != null) {
      pushPreferences.value++;
    }
  }

  /// Build a credential-free ws[s]:// URL for /ws/chat.
  ///
  /// Callers must exchange it through [WsTicketClient] immediately before
  /// connecting. Kept for compatibility with older embedding code; production
  /// transports own their ticket lifecycle directly.
  String buildWsUrl({String? resumeId}) {
    final params = <String, String>{};
    if (cwd.isNotEmpty) params['cwd'] = cwd;
    if (session.isNotEmpty) params['session'] = session;
    if (resumeId != null && resumeId.isNotEmpty) params['resume'] = resumeId;
    return buildMulticcWebSocketUri(
      host: host,
      path: MulticcWsPath.chat,
      query: params,
    ).toString();
  }

  /// Build http[s]:// URL for REST endpoints
  String buildHttpUrl(String path) {
    var h = host.replaceAll(RegExp(r'/$'), '');
    if (!h.startsWith('http')) h = 'http://$h';
    if (isMachineScoped && path.startsWith('/api/')) {
      return '$h/api/machines/$machineId/proxy$path';
    }
    return '$h$path';
  }

  /// 目标电脑的「资源根」路径（`/artifacts`、`/services`、`/plugins`）。
  ///
  /// 只认 [machineResourceUrl] 会接管的路径形态：根相对，或指向环回地址的
  /// 绝对 URL。外站链接不算 —— 聊天里它们照旧原样打开。
  bool isMachineResourcePath(String path) {
    if (!isMachineScoped) return false;
    final uri = Uri.tryParse(path);
    if (uri == null ||
        !RegExp(r'^/(artifacts|services|plugins)/').hasMatch(uri.path)) {
      return false;
    }
    if (uri.hasScheme && !['127.0.0.1', 'localhost', '::1'].contains(uri.host)) {
      return false;
    }
    return true;
  }

  /// 交给系统浏览器 / 剪贴板的页面地址。
  ///
  /// 单机作用域与 [buildHttpUrl] 逐字一致（调用方依赖这一点）。机器作用域：
  /// - `/api/` 仍走机器代理路径（[buildHttpUrl]）；
  /// - `/artifacts|/services|/plugins` 由目标电脑 origin 提供；
  /// - 其它根路径页面指向**入口电脑**，但带上 machine / machineName /
  ///   machineOrigin（token 处理与 [machineFileUrl] 一致），网页端据此进入
  ///   作用域模式，不会误开入口电脑上的数据。
  ///
  /// 只有「机器资源路径 + 目标 origin 未知」会返回 null：调用方必须提示，
  /// 绝不能回落到入口电脑地址。
  String? machinePageUrl(String path) {
    if (!isMachineScoped) return buildHttpUrl(path);
    if (!path.startsWith('/') || path.startsWith('/api/')) {
      return buildHttpUrl(path);
    }
    if (isMachineResourcePath(path)) {
      return machineResourceUrl(path)?.toString();
    }
    final uri = Uri.parse(buildHttpUrl(path));
    return uri
        .replace(
          queryParameters: {
            ...uri.queryParameters,
            'machine': machineId!,
            'machineName': machineName!,
            if (machineOrigin.isNotEmpty) 'machineOrigin': machineOrigin,
            if (token.isNotEmpty) 'token': token,
          },
        )
        .toString();
  }

  /// Browser bootstrap uses the existing HTML token exchange; the final file
  /// request carries only the entry cookie and an explicitly scoped API path.
  Uri machineFileUrl(String path, {bool inline = false}) {
    if (!isMachineScoped || path.isEmpty || path.contains('\u0000')) {
      throw const FormatException('电脑文件路径无效');
    }
    return Uri.parse(buildHttpUrl('/air')).replace(
      queryParameters: {
        'machine': machineId!,
        'machineName': machineName!,
        if (machineOrigin.isNotEmpty) 'machineOrigin': machineOrigin,
        'machineDownload': path,
        if (inline) 'inline': '1',
        if (token.isNotEmpty) 'token': token,
      },
    );
  }

  Uri? machineResourceUrl(String path) {
    if (!isMachineScoped || _machineOrigin.isEmpty) return null;
    final uri = Uri.tryParse(path);
    if (uri == null ||
        !RegExp(r'^/(artifacts|services|plugins)/').hasMatch(uri.path)) {
      return null;
    }
    if (uri.hasScheme && !['127.0.0.1', 'localhost', '::1'].contains(uri.host)) {
      return null;
    }
    return Uri.parse(_machineOrigin).resolve(
      uri.toString().startsWith('/')
          ? uri.toString()
          : '${uri.path}${uri.hasQuery ? '?${uri.query}' : ''}${uri.hasFragment ? '#${uri.fragment}' : ''}',
    );
  }
}
