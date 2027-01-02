import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:http/http.dart' as http;
import 'package:web_socket_channel/io.dart';
import 'package:web_socket_channel/web_socket_channel.dart';

import 'platform_h264_decoder.dart';
import 'remote_lan_resolver.dart';
import 'remote_link.dart';
import 'remote_screen_h264.dart';
import 'remote_screen_p2p.dart';
import 'remote_screen_p2p_webrtc.dart';
import 'remote_screen_rfb.dart';
import 'remote_screen_region.dart';
import 'remote_screen_source.dart';
import 'settings_service.dart';
import 'ws_ticket_service.dart';

/// Transport for the 「🖥 屏幕」 live screen.
///
/// Preferred path is the Agent's RFB stream over /ws/remote-screen (same
/// ws-ticket exchange as every other socket, see MulticcWsPath). When the
/// stream is unavailable — old Agent, macOS < 14, capture denied — the
/// service degrades to the JPEG polling endpoint and keeps serving frames
/// ([fallbackJpeg]); pointer/keyboard input goes through the same guarded
/// /api/remote-screen/input route either way.
enum RemoteScreenMode { connecting, live, fallback }

class RemoteScreenService {
  RemoteScreenService({
    required this.settings,
    WsTicketClient? wsTicketClient,
    WebSocketChannel Function(Uri)? channelFactory,
    http.Client? httpClient,
    H264Decoder? Function()? h264DecoderFactory,
    RemoteLanResolver? lanResolver,
    RtcPeerFactory? rtcPeerFactory,
    List<Duration> liveRetryDelays = const [
      Duration(milliseconds: 300),
      Duration(seconds: 1),
      Duration(seconds: 2),
      Duration(seconds: 4),
    ],
    Duration liveRecoverWindow = const Duration(seconds: 30),
    Duration stableLive = const Duration(seconds: 20),
  }) : _wsAuth = WsTicketConnectionGate(wsTicketClient ?? WsTicketClient()),
       _connectChannel = channelFactory ?? _connectWithTimeout,
       _http = httpClient ?? http.Client(),
       _ownsHttp = httpClient == null,
       _h264Factory = h264DecoderFactory ?? PlatformH264Decoder.create,
       _lanResolver = lanResolver ?? RemoteLanResolver(),
       _rtcPeerFactory = rtcPeerFactory ?? FlutterRtcPeer.create,
       _retryDelays = liveRetryDelays,
       _recoverWindow = liveRecoverWindow,
       _stableLive = stableLive;

  /// 半开连接（手机切后台、换网络后服务端早已断开，这边却等不来 onDone）
  /// 不靠 WS ping 判：弱隧道上 pong 排在整屏像素后面，实测要 3～10 秒才回，
  /// 定死的 ping 超时会把慢而活着的连接误杀。改由两条流各自按「多久没收到
  /// 字节/帧」判死（RFB 见 [RemoteScreenRfb] 的 stallTimeout，H.264 见
  /// [RemoteScreenH264] 的 recoveryTimeout）；这里只给建连加个超时。
  static WebSocketChannel _connectWithTimeout(Uri uri) =>
      IOWebSocketChannel.connect(
        uri,
        connectTimeout: const Duration(seconds: 8),
      );

  final SettingsService settings;
  final WsTicketConnectionGate _wsAuth;
  final WebSocketChannel Function(Uri) _connectChannel;
  final http.Client _http;
  final bool _ownsHttp;
  final H264Decoder? Function() _h264Factory;
  final RemoteLanResolver _lanResolver;
  final RtcPeerFactory _rtcPeerFactory;
  final List<Duration> _retryDelays;
  final Duration _recoverWindow;
  final Duration _stableLive;

  WebSocketChannel? _channel;
  StreamSubscription<dynamic>? _channelSub;
  RemoteScreenP2pMux? _mux;
  RemoteScreenRfb? _rfb;
  RemoteScreenH264? _h264;
  H264Decoder? _pendingDecoder;
  bool _rfbTried = false;
  bool? _serverH264;
  Future<void>? _h264Fetch;
  Timer? _handshakeTimeout;
  Timer? _pollTimer;
  bool _polling = false;
  Duration _pollDelay = const Duration(milliseconds: 700);
  bool _disposed = false;

  // 同一 Wi‑Fi 直连：_lanOrigin 非空 = 远控请求都改走这个局域网 origin。
  String? _lanOrigin;
  // 局域网刚断过一次：这一次重连直接用配置地址，不再等探测（见 _failoverFromLan）。
  bool _skipLanProbeOnce = false;
  RemoteLinkPath _basePath = RemoteLinkPath.relay;
  bool _p2pActive = false;

  // 活流断线自动重连（见 [_recoverLive]）。
  Timer? _retryTimer;
  DateTime? _liveSince;
  DateTime? _recoverSince; // 本轮重连从哪一刻开始；null = 没在重连
  int _retryAttempt = 0;
  int _quickDrops = 0;
  int _regionEpoch = 0;
  ScreenRegion? region;
  ScreenRegion? viewRegion;

  RemoteScreenMode mode = RemoteScreenMode.connecting;
  String? error;

  /// 本机桌面 Agent 的主修饰键（能力画像的 `modifier`）：Mac 是 "cmd"，
  /// Linux 是 "ctrl"。键盘条的 ⌘ 快捷键按它换成 Ctrl（与 Web 的 ctrlMod 一致）；
  /// 取不到时按 Mac 处理（默认 "cmd"）。
  String hostModifier = 'cmd';

  /// 画面当前走哪条路（状态栏显示用）。
  final ValueNotifier<RemoteLinkPath> linkPath = ValueNotifier(
    RemoteLinkPath.relay,
  );

  /// RFB 会话（兼容旧调用方/测试；页面请用 [source]）。
  RemoteScreenRfb? get rfb => _rfb;

  /// 当前活流源：H.264（高清流畅）优先，其次 RFB；都没连上时为 null。
  ScreenSource? get source => _h264 ?? _rfb;
  bool get h264Active => _h264 != null;

  /// Latest JPEG frame while in fallback mode (null otherwise).
  Uint8List? fallbackJpeg;
  int fallbackWidth = 0;
  int fallbackHeight = 0;

  final _frames = StreamController<void>.broadcast();
  Stream<void> get onFrame => _frames.stream;
  final _modeCtrl = StreamController<void>.broadcast();
  Stream<void> get onModeChange => _modeCtrl.stream;

  Map<String, String> get _headers {
    final h = <String, String>{'Content-Type': 'application/json'};
    if (settings.token.isNotEmpty) h['X-Access-Token'] = settings.token;
    return h;
  }

  /// 远控请求的 origin：走局域网直连后一律用它，否则就是配置地址。
  ///
  /// 只在本 service 里用 —— 页面/其它功能的请求仍各自走 SettingsService。
  String _httpUrl(String path) {
    if (settings.isMachineScoped) return settings.buildHttpUrl(path);
    var base = (_lanOrigin ?? settings.host).replaceAll(RegExp(r'/$'), '');
    if (!base.startsWith('http')) base = 'http://$base';
    return '$base$path';
  }

  /// 活流 WebSocket 的主机部分（局域网直连时是服务端自报的私网地址）。
  String get _wsHost => _lanOrigin ?? settings.host;

  /// 画面这一层走哪条路：p2p 由 P2P 复用器实时上报，其余看是否采用了
  /// 局域网地址（配置地址本身就是私网地址时也算局域网）。
  void _publishLinkPath() {
    if (_disposed) return;
    final next = _p2pActive ? RemoteLinkPath.p2p : _basePath;
    if (linkPath.value != next) linkPath.value = next;
  }

  void _setBasePath(RemoteLinkPath path) {
    _basePath = path;
    _publishLinkPath();
  }

  /// 建连前解析走哪条路（见 [RemoteLanResolver]）：采用局域网 origin 后，
  /// capabilities / 换票 / WS / input / 轮询帧全都改走它。
  Future<void> _prepareLink() async {
    if (_disposed) return;
    if (settings.isMachineScoped) {
      _lanOrigin = null;
      _setBasePath(RemoteLinkPath.relay);
      return;
    }
    _p2pActive = false;
    final configured = settings.host.trim();
    if (configured.isEmpty) {
      _lanOrigin = null;
      return;
    }
    if (RemoteLanResolver.isLocalOrigin(configured)) {
      // 配置地址本身就在局域网/回环（模拟器连 localhost 也走这里）。
      _lanOrigin = null;
      _setBasePath(RemoteLinkPath.lan);
      return;
    }
    if (_skipLanProbeOnce) {
      _skipLanProbeOnce = false;
      _setBasePath(RemoteLinkPath.relay);
      return;
    }
    String? origin;
    try {
      origin = await _lanResolver.resolve(
        configuredHost: configured,
        token: settings.token,
      );
    } catch (_) {
      origin = null;
    }
    if (_disposed) return;
    _lanOrigin = origin;
    _setBasePath(origin == null ? RemoteLinkPath.relay : RemoteLinkPath.lan);
  }

  /// 局域网这条路断了（最常见：手机离开 Wi‑Fi）。立刻改回配置地址重连，
  /// 并且这次失败不计入「快速掉线」计数 —— 它不是链路质量差，是换网了。
  /// 再下一次重连会重新探测局域网。
  void _failoverFromLan() {
    _lanOrigin = null;
    _lanResolver.invalidate();
    _skipLanProbeOnce = true;
    _quickDrops = 0;
    _wsAuth.invalidate();
    _handshakeTimeout?.cancel();
    _cancelRecover();
    _stopLive();
    _rfbTried = false;
    _recoverSince = DateTime.now();
    _retryAttempt = 0;
    _setMode(RemoteScreenMode.connecting, null);
    _setBasePath(RemoteLinkPath.relay);
    _armHandshake();
    unawaited(_connectPreferred());
  }

  /// 连接活流：H.264 高清流畅模式优先（本机有平台解码器且 Agent 提供了
  /// h264.sock 时），失败自动退回 RFB，再失败落到 JPEG 轮询。
  void connectLive() {
    if (_disposed) return;
    // 旧连接的关闭回调晚到时不许再触发降级/重连（它已不是当前这次）。
    _wsAuth.invalidate();
    _cancelRecover();
    _quickDrops = 0;
    _regionEpoch++;
    region = viewRegion = null;
    _setMode(RemoteScreenMode.connecting, null);
    _stopFallback();
    _stopLive();
    _rfbTried = false;
    _armHandshake();
    unawaited(_connectPreferred());
  }

  void _armHandshake() {
    _handshakeTimeout?.cancel();
    _handshakeTimeout = Timer(const Duration(seconds: 8), () {
      if (mode == RemoteScreenMode.connecting && !_disposed) _failLive();
    });
  }

  Future<void> _connectPreferred() async {
    // 能力查询与选路互不依赖：并行发出，首次开屏不用在慢隧道上多等一个往返。
    if (region == null && _serverH264 == null) _h264Fetch ??= _fetchH264();
    await _prepareLink();
    if (_disposed || mode != RemoteScreenMode.connecting) return;
    _armHandshake();
    final h264 = await _canUseH264();
    if (_disposed || mode != RemoteScreenMode.connecting) return;
    if (!h264) {
      _startRfb();
      return;
    }
    await _startH264();
  }

  /// 只有「服务端说了有 h264.sock」且「本机平台解码器可用」才走 H.264。
  /// 任一未知（老 server / 测试桩 / 桌面端）都直接 RFB，保持旧行为。
  Future<bool> _canUseH264() async {
    if (region != null) return false;
    if (_serverH264 == null) {
      _h264Fetch ??= _fetchH264();
      await _h264Fetch;
      _h264Fetch = null;
    }
    if (_serverH264 != true) return false;
    final decoder = _h264Factory();
    if (decoder == null) return false;
    _pendingDecoder = decoder;
    return true;
  }

  Future<void> _fetchH264() async {
    try {
      final res = await _http
          .get(
            Uri.parse(_httpUrl('/api/remote-screen/capabilities')),
            headers: _headers,
          )
          .timeout(const Duration(seconds: 3));
      if (res.statusCode == 200) {
        final decoded = jsonDecode(res.body);
        final streams = decoded is Map ? decoded['streams'] : null;
        _serverH264 = streams is Map && streams['h264'] == true;
      }
    } catch (_) {
      // 问不到就按没有处理：RFB 是既有路径，不会因此少了功能。
    }
  }

  Future<void> _startH264() async {
    H264Decoder? decoder;
    RemoteScreenP2pMux? mux;
    try {
      final attempt = _wsAuth.begin(
        socketUri: buildMulticcWebSocketUri(
          host: _wsHost,
          path: MulticcWsPath.remoteScreen,
          query: const {'mode': 'h264'},
        ),
        ticketEndpoint: Uri.parse(_httpUrl('/api/auth/ws-ticket')),
        accessToken: settings.token,
      );
      final url = await attempt.authorizedUri;
      if (_disposed ||
          !attempt.isCurrent ||
          mode != RemoteScreenMode.connecting) {
        return;
      }
      decoder = _pendingDecoder ?? _h264Factory();
      _pendingDecoder = null;
      if (decoder == null || !await decoder.open()) {
        await decoder?.close();
        decoder = null;
        throw StateError('h264-decoder-unavailable');
      }
      if (_disposed ||
          !attempt.isCurrent ||
          mode != RemoteScreenMode.connecting) {
        await decoder.close();
        return;
      }
      final channel = _connectChannel(url);
      _channel = channel;
      // WS 既是中继也是 P2P 信令；复用器决定帧从哪条通道交给解码器。
      // 一条连接断开可能同时报 onError / onDone / onClosed，只算一次。
      var transportClosed = false;
      void handleClosed() {
        if (transportClosed) return;
        transportClosed = true;
        if (!_disposed && attempt.isCurrent) _failLive();
      }

      RemoteScreenH264? session;
      final activeMux = RemoteScreenP2pMux(
        peerFactory: _rtcPeerFactory,
        sendWs: (Uint8List bytes) {
          if (attempt.isCurrent) channel.sink.add(bytes);
        },
        sendSignal: (Map<String, dynamic> signal) {
          if (attempt.isCurrent) channel.sink.add(jsonEncode(signal));
        },
        onDirectChanged: (bool direct) {
          if (_disposed || !attempt.isCurrent) return;
          _p2pActive = direct;
          session?.onTransportChanged();
          _publishLinkPath();
        },
      );
      mux = activeMux;
      _mux = activeMux;
      _channelSub = channel.stream.listen(
        (dynamic data) {
          if (_disposed || !attempt.isCurrent) return;
          if (data is String) {
            activeMux.onWsText(data);
          } else if (data is Uint8List) {
            activeMux.onWsBinary(data);
          } else if (data is List<int>) {
            activeMux.onWsBinary(Uint8List.fromList(data));
          }
        },
        onError: (Object _) => handleClosed(),
        onDone: handleClosed,
      );
      session = RemoteScreenH264(
        incoming: activeMux.frames,
        send: activeMux.send,
        sendPointer: activeMux.sendPointer,
        sendControl: activeMux.sendControl,
        decoder: decoder,
        onClosed: handleClosed,
        onFrame: _onLiveFrame,
        onStallFallback: activeMux.fallbackToRelay,
      );
      _h264 = session;
      unawaited(session.run().catchError((Object _) => handleClosed()));
    } catch (_) {
      unawaited(decoder?.close());
      final started = mux;
      if (started != null) {
        if (_mux == started) _mux = null;
        unawaited(started.dispose());
      }
      if (!_disposed && mode == RemoteScreenMode.connecting) _startRfb();
    }
  }

  void _startRfb() {
    if (_disposed || mode != RemoteScreenMode.connecting) return;
    unawaited(_pendingDecoder?.close() ?? Future<void>.value());
    _pendingDecoder = null;
    _rfbTried = true;
    _armHandshake();
    late WsTicketAttempt attempt;
    try {
      attempt = _wsAuth.begin(
        socketUri: buildMulticcWebSocketUri(
          host: _wsHost,
          path: MulticcWsPath.remoteScreen,
        ),
        ticketEndpoint: Uri.parse(_httpUrl('/api/auth/ws-ticket')),
        accessToken: settings.token,
      );
    } catch (_) {
      _enterFallback();
      return;
    }
    unawaited(
      _connectAuthorized(attempt).catchError((Object _) {
        if (!_disposed && attempt.isCurrent) _failLive();
      }),
    );
  }

  Future<void> _connectAuthorized(WsTicketAttempt attempt) async {
    final url = await attempt.authorizedUri;
    if (_disposed || !attempt.isCurrent) return;
    final channel = _connectChannel(url);
    if (_disposed || !attempt.isCurrent) {
      await channel.sink.close();
      return;
    }
    _stopLive();
    _channel = channel;
    _rfb = RemoteScreenRfb(
      incoming: channel.stream.map<Uint8List>(
        (dynamic d) => d is Uint8List ? d : Uint8List.fromList(d as List<int>),
      ),
      send: (Uint8List bytes) {
        if (!attempt.isCurrent) return;
        channel.sink.add(bytes);
      },
      onClosed: () {
        if (!_disposed && attempt.isCurrent) _failLive();
      },
      onFrame: _onRfbFrame,
    );
    unawaited(
      _rfb!.run().catchError((Object _) {
        if (!_disposed && attempt.isCurrent) _failLive();
      }),
    );
  }

  void _onRfbFrame() {
    final r = _rfb;
    if (r != null &&
        r.width > 0 &&
        r.hasFrame &&
        mode != RemoteScreenMode.live) {
      _becomeLive();
    }
    _frames.add(null);
  }

  void _onLiveFrame() {
    final h = _h264;
    if (h != null && h.width > 0 && mode != RemoteScreenMode.live) {
      _becomeLive();
    }
    _frames.add(null);
  }

  void _becomeLive() {
    _handshakeTimeout?.cancel();
    _handshakeTimeout = null;
    _liveSince = DateTime.now();
    _recoverSince = null;
    _retryAttempt = 0;
    _setMode(RemoteScreenMode.live, null);
  }

  /// App 从后台回到前台：切后台期间连接多半已被服务端 pong 超时断掉、iOS 的
  /// 硬件解码会话也已失效，直接按「高清优先」重连，比等心跳 / 看门狗判死快。
  /// 框选裁剪（JPEG 轮询）是 HTTP，回来自己就续上，不打断。
  void resumeLive() {
    if (_disposed || region != null) return;
    connectLive();
  }

  /// 活流断了/超时。跑起来过的流先自动重连（仍是高清优先）；起不来才降级：
  /// H.264 退 RFB，RFB 退 JPEG 轮询。
  void _failLive() {
    if (_disposed) return;
    final wasLive = mode == RemoteScreenMode.live;
    // 局域网这条路连不通/断了：直接改回配置地址重连，不在这里走
    // H.264→RFB→轮询的降级链（那条链每一步都还要再撞一次同一个坏地址）。
    //
    // 例外：还没试过 RFB 的首次 H.264 失败 —— 那可能是编码/解码问题而非网络，
    // 先让 RFB 在同一个局域网地址上试一次，再决定要不要换回中继。
    if (mode != RemoteScreenMode.fallback &&
        _lanOrigin != null &&
        (wasLive || _rfbTried || _recoverSince != null)) {
      _failoverFromLan();
      return;
    }
    _stopLive();
    if (mode == RemoteScreenMode.fallback) return;
    if (region == null &&
        (wasLive || _recoverSince != null) &&
        _recoverLive(wasLive)) {
      return;
    }
    _recoverSince = null;
    if (!_rfbTried) {
      // 已经在 live 的 H.264 断了：先退回「连接中」，重新走 RFB。
      _setMode(RemoteScreenMode.connecting, null);
      _startRfb();
      return;
    }
    _enterFallback();
  }

  /// 跑起来过的活流断了（App 切后台回来、移动网络抖一下、隧道换线、Agent
  /// 重启）：退避后重新走一遍高清优先的连接，而不是一断就降到 RFB / 轮询、
  /// 再也回不来。重连在 [_recoverWindow] 内一直起不来，或者连着几次都是刚连上
  /// 就断（[_stableLive] 内），才交给原来的降级链。
  bool _recoverLive(bool wasLive) {
    final now = DateTime.now();
    if (wasLive) {
      final since = _liveSince;
      final lived = since == null ? Duration.zero : now.difference(since);
      _quickDrops = lived < _stableLive ? _quickDrops + 1 : 1;
      if (_quickDrops > 3) return false;
      _recoverSince = now;
      _retryAttempt = 0;
    } else if (now.difference(_recoverSince!) >= _recoverWindow) {
      return false;
    }
    final delay =
        _retryDelays[_retryAttempt < _retryDelays.length
            ? _retryAttempt
            : _retryDelays.length - 1];
    _retryAttempt++;
    // 一条连接断开会同时报 onClosed 和 run() 的错误：作废它，第二次回报
    // 不许被当成「重连也失败了」。
    _wsAuth.invalidate();
    _handshakeTimeout?.cancel();
    _setMode(RemoteScreenMode.connecting, null);
    _retryTimer?.cancel();
    _retryTimer = Timer(delay, () {
      _retryTimer = null;
      if (_disposed || mode != RemoteScreenMode.connecting) return;
      _rfbTried = false;
      _armHandshake();
      unawaited(_connectPreferred());
    });
    return true;
  }

  void _cancelRecover() {
    _retryTimer?.cancel();
    _retryTimer = null;
    _recoverSince = null;
    _retryAttempt = 0;
  }

  /// 权限门：Agent 的屏幕录制 / 辅助功能授权状态（与 Web Air 全局设置
  /// 「检查授权」同源的 /api/system/agent-permissions）。`applicable=false`
  /// 表示非 macOS 或无法判定，调用方应直接放行。
  Future<Map<String, dynamic>> agentPermissions() async {
    try {
      final headers = <String, String>{};
      if (settings.token.isNotEmpty) {
        headers['X-Access-Token'] = settings.token;
      }
      final res = await _http
          .get(
            Uri.parse(_httpUrl('/api/system/agent-permissions')),
            headers: headers,
          )
          .timeout(const Duration(seconds: 10));
      final decoded = jsonDecode(res.body);
      return decoded is Map<String, dynamic>
          ? decoded
          : {'ok': false, 'applicable': false};
    } catch (_) {
      return {'ok': false, 'applicable': false};
    }
  }

  /// Air 和聊天入口共用一次性探测。只读能力，不连接画面或请求控制。
  static Future<bool?> probeSupport(
    SettingsService settings, {
    http.Client? httpClient,
  }) async {
    final probe = RemoteScreenService(
      settings: settings,
      httpClient: httpClient,
    );
    try {
      return await probe.supportsRemoteScreen();
    } finally {
      probe.dispose();
    }
  }

  /// 这台机器上的桌面 Agent 到底能不能做远程屏幕
  /// （`GET /api/remote-screen/capabilities`，画像见 `native/remote/src/host.rs`）。
  ///
  /// 返回 `false` = 服务端明确说本平台不支持（Windows / Linux 还没写 agent）；
  /// 返回 `null` = 问不到（老 server 没有这条路由、或这一次请求失败）。
  /// 调用方只在拿到**明确的 false** 时才收敛入口：探测失败不该把功能藏掉，
  /// 宁可让用户点进去看到 `platform-unsupported` 的真实文案。
  /// 与 Web 端 `public/chat-remote-screen.js` 的 `loadCaps()` 同一策略。
  Future<bool?> supportsRemoteScreen() async {
    try {
      final res = await _http
          .get(
            Uri.parse(_httpUrl('/api/remote-screen/capabilities')),
            headers: _headers,
          )
          .timeout(const Duration(seconds: 10));
      if (res.statusCode != 200) return null;
      final decoded = jsonDecode(res.body);
      if (decoded is Map<String, dynamic>) {
        // 顺手记住有没有 h264.sock，connectLive 就不用再问一次。
        final streams = decoded['streams'];
        if (streams is Map && streams['h264'] is bool) {
          _serverH264 = streams['h264'] as bool;
        }
        final modifier = decoded['modifier'];
        if (modifier is String && modifier.isNotEmpty) {
          hostModifier = modifier;
        }
        if (decoded['supported'] is bool) return decoded['supported'] as bool;
      }
      return null;
    } catch (_) {
      return null;
    }
  }

  /// 打开系统设置里对应权限的面板（服务端只放行本机请求；远程访客会拿到
  /// 403，UI 据此只显示提示文案不给按钮）。
  Future<void> openPermission(String permission) async {
    try {
      await _http
          .post(
            Uri.parse(_httpUrl('/api/system/agent-permissions/open')),
            headers: _headers,
            body: jsonEncode({'permission': permission}),
          )
          .timeout(const Duration(seconds: 10));
    } catch (_) {}
  }

  /// 仅用户点击时重启桌面 Agent；状态轮询不调用此方法。
  Future<Map<String, dynamic>> restartAgentPermissions() async {
    try {
      final res = await _http
          .post(
            Uri.parse(_httpUrl('/api/system/agent-permissions/restart')),
            headers: _headers,
            body: '{}',
          )
          .timeout(const Duration(seconds: 20));
      final decoded = jsonDecode(res.body);
      if (decoded is Map<String, dynamic>) {
        return {
          ...decoded,
          'ok': res.statusCode == 200 && decoded['ok'] == true,
        };
      }
    } catch (_) {}
    return {'ok': false, 'error': 'network'};
  }

  /// 只在用户点击时提交唤起；普通状态检查不会尝试解锁。
  Future<Map<String, dynamic>> wakeScreen({bool request = false}) async {
    try {
      final uri = Uri.parse(_httpUrl('/api/remote-screen/wake'));
      final res =
          await (request
                  ? _http.post(uri, headers: _headers, body: '{}')
                  : _http.get(uri, headers: _headers))
              .timeout(Duration(seconds: request ? 35 : 10));
      final decoded = jsonDecode(res.body);
      if (decoded is Map<String, dynamic>) {
        return {
          ...decoded,
          'ok': res.statusCode == 200 && decoded['ok'] == true,
        };
      }
    } catch (_) {}
    return {'ok': false, 'message': '无法连接本机，请检查连接后手动重试。'};
  }

  static bool desktopPermissionsReady(Map<String, dynamic> perms) =>
      perms['ok'] != true ||
      perms['applicable'] != true ||
      (perms['accessibility'] == true && perms['screenRecording'] == true);

  // 权限门只关心屏幕录制 + 辅助功能：输入监控只影响可选的 Esc 急停，不再是必需权限。
  static bool allPermissionsReady(Map<String, dynamic> perms) =>
      perms['ok'] == true &&
      perms['accessibility'] == true &&
      perms['screenRecording'] == true;

  /// 读远端剪贴板（`{ok,text,truncated?}`）。
  ///
  /// 只在用户点按时调用：剪贴板里常有密码 / 验证码，不做后台同步、不轮询。
  /// 老 Agent 会回 `clipboard-unavailable`（见 docs/desktop-agent-protocol.md）。
  Future<Map<String, dynamic>> readClipboard() async {
    try {
      final res = await _http
          .get(
            Uri.parse(_httpUrl('/api/remote-screen/clipboard')),
            headers: _headers,
          )
          .timeout(const Duration(seconds: 12));
      final decoded = jsonDecode(res.body);
      if (decoded is Map<String, dynamic>) return decoded;
    } catch (_) {}
    return {'ok': false, 'error': 'network'};
  }

  /// 把文本写进远端剪贴板。之后要么用户自己按 ⌘V，要么页面再发一次和弦。
  Future<Map<String, dynamic>> writeClipboard(String text) async {
    try {
      final res = await _http
          .post(
            Uri.parse(_httpUrl('/api/remote-screen/clipboard')),
            headers: _headers,
            body: jsonEncode({'text': text}),
          )
          .timeout(const Duration(seconds: 20));
      final decoded = jsonDecode(res.body);
      if (decoded is Map<String, dynamic>) return decoded;
    } catch (_) {}
    return {'ok': false, 'error': 'network'};
  }

  /// One guarded input op (click / type / press / status / resume / release).
  Future<Map<String, dynamic>> inputOp(Map<String, dynamic> body) async {
    try {
      final res = await _http
          .post(
            Uri.parse(_httpUrl('/api/remote-screen/input')),
            headers: _headers,
            body: jsonEncode(body),
          )
          .timeout(const Duration(seconds: 12));
      final decoded = jsonDecode(res.body);
      return decoded is Map<String, dynamic> ? decoded : {'ok': false};
    } catch (_) {
      return {'ok': false, 'error': 'network'};
    }
  }

  /// Probe logical screen dimensions; RFB dimensions can be reduced.
  Future<bool> ensureScreenSize() async {
    if (fallbackWidth > 0 && fallbackHeight > 0) return true;
    try {
      final res = await _http
          .head(
            Uri.parse(_httpUrl('/api/remote-screen/frame')),
            headers: _headers,
          )
          .timeout(const Duration(seconds: 12));
      if (_disposed || res.statusCode != 200) return false;
      fallbackWidth =
          int.tryParse(_header(res.headers, 'x-screen-width') ?? '') ?? 0;
      fallbackHeight =
          int.tryParse(_header(res.headers, 'x-screen-height') ?? '') ?? 0;
      return fallbackWidth > 0 && fallbackHeight > 0;
    } catch (_) {
      return false;
    }
  }

  /// Switch to native-pixel source crops. Invalidate both late RFB callbacks
  /// and late JPEG requests before allowing any input in the new geometry.
  void selectRegion(ScreenRegion? next) {
    if (_disposed) return;
    _regionEpoch++;
    region = next;
    viewRegion = null;
    fallbackJpeg = null;
    _wsAuth.invalidate();
    _enterFallback();
    _frames.add(null);
  }

  void _enterFallback() {
    if (_disposed) return;
    _cancelRecover();
    _handshakeTimeout?.cancel();
    _handshakeTimeout = null;
    _stopLive();
    if (mode != RemoteScreenMode.fallback) {
      _setMode(RemoteScreenMode.fallback, null);
    }
    _pollTimer?.cancel();
    _pollTimer = null;
    unawaited(_pollFrame());
  }

  Future<void> _pollFrame() async {
    if (_polling || _disposed) return;
    _polling = true;
    final epoch = _regionEpoch;
    final selected = region;
    final started = DateTime.now();
    try {
      final headers = <String, String>{};
      if (settings.token.isNotEmpty) {
        headers['X-Access-Token'] = settings.token;
      }
      final res = await _http
          .get(
            Uri.parse(_httpUrl('/api/remote-screen/frame')).replace(
              queryParameters: selected?.toMap().map(
                (k, v) => MapEntry(k, '$v'),
              ),
            ),
            headers: headers,
          )
          .timeout(const Duration(seconds: 10));
      if (_disposed || epoch != _regionEpoch) return;
      if (res.statusCode == 200 && res.bodyBytes.isNotEmpty) {
        double? headerNumber(String name) =>
            double.tryParse(_header(res.headers, name) ?? '');
        final rw = headerNumber('x-region-width');
        viewRegion = rw == null
            ? null
            : ScreenRegion(
                headerNumber('x-region-x') ?? 0,
                headerNumber('x-region-y') ?? 0,
                rw,
                headerNumber('x-region-height') ?? 0,
              );
        if (selected != null &&
            (viewRegion == null || viewRegion!.height <= 0)) {
          error = 'region-unavailable';
          _modeCtrl.add(null);
          return;
        }
        fallbackJpeg = res.bodyBytes;
        // dart:io 与 MockClient 对响应头大小写的保留不一致，按名查找必须
        // 大小写不敏感（X-Screen-Width / x-screen-width 都要能命中）。
        fallbackWidth =
            int.tryParse(_header(res.headers, 'x-screen-width') ?? '') ??
            fallbackWidth;
        fallbackHeight =
            int.tryParse(_header(res.headers, 'x-screen-height') ?? '') ??
            fallbackHeight;
        _frames.add(null);
      }
    } catch (_) {
      // Keep polling; the UI shows the last frame plus a status line.
    } finally {
      _polling = false;
      if (!_disposed &&
          mode == RemoteScreenMode.fallback &&
          epoch != _regionEpoch) {
        // A region change arrived while the previous request was in flight.
        // The new fallback request was skipped by [_polling], so start it now.
        unawaited(_pollFrame());
      } else if (!_disposed &&
          epoch == _regionEpoch &&
          mode == RemoteScreenMode.fallback) {
        // Capture and network time are the useful signal for JPEG fallback.
        // Schedule from completion so a slow request can never overlap the
        // next one. Keep a small floor for responsiveness and a ceiling for
        // a broken link, while smoothing one unusually slow capture.
        final elapsed = DateTime.now().difference(started).inMilliseconds;
        final desired = (elapsed * 1.5).round().clamp(300, 2000).toInt();
        final smoothed = ((_pollDelay.inMilliseconds * 0.7) + (desired * 0.3))
            .round()
            .clamp(300, 2000)
            .toInt();
        _pollDelay = Duration(milliseconds: smoothed);
        _pollTimer?.cancel();
        _pollTimer = Timer(_pollDelay, () {
          _pollTimer = null;
          unawaited(_pollFrame());
        });
      }
    }
  }

  void _setMode(RemoteScreenMode next, String? err) {
    mode = next;
    error = err;
    _modeCtrl.add(null);
  }

  static String? _header(Map<String, String> headers, String lowerName) {
    for (final entry in headers.entries) {
      if (entry.key.toLowerCase() == lowerName) return entry.value;
    }
    return null;
  }

  void _stopLive() {
    _h264?.dispose();
    _h264 = null;
    _channelSub?.cancel();
    _channelSub = null;
    final mux = _mux;
    _mux = null;
    if (mux != null) unawaited(mux.dispose());
    unawaited(_pendingDecoder?.close() ?? Future<void>.value());
    _pendingDecoder = null;
    _channel?.sink.close().catchError((Object _) {});
    _channel = null;
    _rfb = null;
    if (_p2pActive) {
      _p2pActive = false;
      _publishLinkPath();
    }
  }

  void _stopFallback() {
    _pollTimer?.cancel();
    _pollTimer = null;
  }

  void dispose() {
    _disposed = true;
    _wsAuth.invalidate();
    _cancelRecover();
    _handshakeTimeout?.cancel();
    _stopLive();
    _stopFallback();
    _lanResolver.close();
    unawaited(_frames.close());
    unawaited(_modeCtrl.close());
    linkPath.dispose();
    if (_ownsHttp) _http.close();
  }
}
