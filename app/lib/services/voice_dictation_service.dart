// VoiceDictationService — 输入框麦克风的流式听写（Flutter 端口）。
//
// 对齐 web 的 public/voice-stream.js + chat-composer.js 的语音 HUD：
//   麦克风 → PCM16LE 单声道帧 → /ws/voice → 边说边回 partial/final →
//   final 变动后去抖调用 /api/voice/refine 润色 → 用户点提交时取 refined || raw（见 [autoRefine]）。
//
// 与旧的「录 m4a → /api/voice/stt → 面板」相比，用户在说的过程中就能看见文字，
// 也不用等整段上传。旧流程保留在 input_bar 里当回退：这条链路依赖 /ws/voice
// 与后端 ASR provider，任一不可用时仍要有能用的语音输入。
//
// 服务端契约见 plugins/voice/voice-asr.js 的 handleVoiceWs：
//   → {type:'start', provider, lang}      ← {type:'ready', provider, sampleRate}
//   → 二进制 PCM16LE 帧                    ← {type:'partial'|'final', text}  (text 是累计全文)
//   → {type:'stop'}                        ← {type:'done', text} / {type:'error', message}

import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:http/http.dart' as http;
import 'package:record/record.dart';
import 'package:web_socket_channel/io.dart';
import 'package:web_socket_channel/web_socket_channel.dart';

import 'settings_service.dart';
import 'ws_ticket_service.dart';

enum VoiceDictationState {
  idle,
  starting,
  listening,
  finalizing,
  done,
  failed,
}

/// 失败原因。UI 负责翻译；[VoiceDictationService.errorDetail] 里是服务端原文，
/// 只在 [asr] 时有意义。
enum VoiceDictationError { none, connect, microphone, asr }

/// 一次听写的产物。[text] 是要发出去的那一句（有润色用润色），[raw]/[refined]
/// 一起回传给 /api/voice/feedback，用于评估润色质量。
class VoiceDictationResult {
  final String raw;
  final String refined;
  final String text;

  const VoiceDictationResult({
    required this.raw,
    required this.refined,
    required this.text,
  });

  bool get isEmpty => text.isEmpty;
}

/// 一路已经打开的麦克风。[frames] 是 PCM16LE 单声道帧流。
class VoiceMic {
  final Stream<Uint8List> frames;
  final Future<void> Function() close;

  const VoiceMic({required this.frames, required this.close});
}

/// 按采样率开麦；权限被拒时返回 null。
typedef VoiceMicOpener = Future<VoiceMic?> Function(int sampleRate);

/// 单声道 PCM16LE 线性重采样。
///
/// 开麦默认按 16kHz 并行启动；如果服务端 `ready` 要求的采样率不是 16kHz（例如
/// OpenAI Realtime 的 24kHz），就在客户端直接重采样，避免停麦重启带来的卡顿与丢字。
Uint8List resamplePcm16Le(Uint8List input, int fromRate, int toRate) {
  if (fromRate <= 0 || toRate <= 0 || fromRate == toRate || input.length < 2) {
    return input;
  }
  final inSamples = input.length ~/ 2;
  if (inSamples == 0) return Uint8List(0);
  final outSamples = ((inSamples * toRate) / fromRate).round();
  if (outSamples <= 0) return Uint8List(0);

  final inData = ByteData.sublistView(input);
  final out = Uint8List(outSamples * 2);
  final outData = ByteData.sublistView(out);
  final ratio = fromRate / toRate;

  for (var i = 0; i < outSamples; i++) {
    final srcPos = i * ratio;
    var idx0 = srcPos.floor();
    if (idx0 >= inSamples) idx0 = inSamples - 1;
    final idx1 = idx0 + 1 < inSamples ? idx0 + 1 : inSamples - 1;
    final frac = srcPos - idx0;
    final s0 = inData.getInt16(idx0 * 2, Endian.little);
    final s1 = inData.getInt16(idx1 * 2, Endian.little);
    final sample = (s0 + (s1 - s0) * frac).round().clamp(-32768, 32767);
    outData.setInt16(i * 2, sample, Endian.little);
  }
  return out;
}

Uint8List _concatBytes(List<Uint8List> chunks, int totalBytes) {
  if (chunks.isEmpty || totalBytes <= 0) return Uint8List(0);
  if (chunks.length == 1) return chunks.first;
  final out = Uint8List(totalBytes);
  var offset = 0;
  for (final chunk in chunks) {
    out.setRange(offset, offset + chunk.length, chunk);
    offset += chunk.length;
  }
  return out;
}

/// 包装一条 `/ws/voice` 通道：由于 `IOWebSocketChannel.stream` 是单订阅流，
/// 只订阅一次并在整个连接生命周期内（prewarm → 活跃听写 → draining → 空闲热池 →
/// 下一轮/下一实例复用）通过切换回调路由事件，避免重复 listen 抛错。
class _PooledVoiceSocket {
  final WebSocketChannel channel;
  final String key;
  late final StreamSubscription<dynamic> _sub;
  bool _closed = false;

  bool get isClosed => _closed;

  void Function(dynamic data)? onData;
  void Function()? onError;
  void Function()? onDone;

  _PooledVoiceSocket({required this.channel, required this.key}) {
    _sub = channel.stream.listen(
      (data) {
        if (_closed) return;
        onData?.call(data);
      },
      onError: (_) {
        if (_closed) return;
        _closed = true;
        final cb = onError;
        clearHandlers();
        cb?.call();
      },
      onDone: () {
        if (_closed) return;
        _closed = true;
        final cb = onDone;
        clearHandlers();
        cb?.call();
      },
      cancelOnError: true,
    );
  }

  void clearHandlers() {
    onData = null;
    onError = null;
    onDone = null;
  }

  void send(dynamic data) {
    channel.sink.add(data);
  }

  void close() {
    if (_closed) return;
    _closed = true;
    clearHandlers();
    unawaited(_sub.cancel());
    try {
      channel.sink.close();
    } catch (_) {}
  }
}

class _IdleSocketEntry {
  final _PooledVoiceSocket socket;
  final Timer timer;

  _IdleSocketEntry(this.socket, this.timer);
}

class _DrainingSocketEntry {
  final _PooledVoiceSocket socket;
  final Timer timer;

  _DrainingSocketEntry(this.socket, this.timer);
}

/// `/ws/voice` 热连接池（对齐 Web `public/voice-stream.js` 的 `_wsPool`）。
///
/// 维护三类状态：
/// - `_idle`：按 `host|token` 索引的空闲健康连接，带空闲 TTL 自动关闭；
/// - `_draining`：cancel / 未收 done 的 commit 转入后台排空，收到服务端 `done`
///   后干净归还 `_idle`，超时或出错则关闭，期间不会被新一轮 `start()` 误抢；
/// - `_prewarming`：按 `host|token` 去重的后台静默预连任务。
class _VoiceWsPool {
  final Map<String, _IdleSocketEntry> _idle = <String, _IdleSocketEntry>{};
  final Set<_DrainingSocketEntry> _draining = <_DrainingSocketEntry>{};
  final Map<String, Future<void>> _prewarming = <String, Future<void>>{};
  int _epoch = 0;

  int get epoch => _epoch;
  int get drainingCount => _draining.length;

  bool hasIdle(String key) {
    final entry = _idle[key];
    return entry != null && !entry.socket.isClosed;
  }

  Future<void>? inFlightPrewarm(String key) => _prewarming[key];

  void setInFlightPrewarm(String key, Future<void> future) {
    _prewarming[key] = future;
  }

  void clearInFlightPrewarm(String key, Future<void> future) {
    if (identical(_prewarming[key], future)) {
      _prewarming.remove(key);
    }
  }

  /// 取出并移出一条指定 `key` 的空闲热连接。
  _PooledVoiceSocket? take(String key) {
    final entry = _idle.remove(key);
    if (entry == null) return null;
    entry.timer.cancel();
    entry.socket.clearHandlers();
    if (entry.socket.isClosed) {
      return null;
    }
    return entry.socket;
  }

  /// 关闭并移除所有 `key != keepKey` 的空闲连接（切换服务器或 token 时立即释放旧连接）。
  void evictOthers({required String keepKey}) {
    final staleKeys = _idle.keys.where((k) => k != keepKey).toList();
    for (final k in staleKeys) {
      final entry = _idle.remove(k);
      if (entry != null) {
        entry.timer.cancel();
        entry.socket.close();
      }
    }
  }

  /// 将一条确认处于干净空闲态（已收到服务端 `done` 或刚建连尚未 `start`）的通道
  /// 放入热池并启动空闲 TTL 定时器。
  void park(
    _PooledVoiceSocket socket, {
    required Duration ttl,
    bool replaceExisting = true,
  }) {
    if (socket.isClosed || socket.key.isEmpty || ttl <= Duration.zero) {
      socket.close();
      return;
    }
    final existing = _idle[socket.key];
    if (existing != null && !identical(existing.socket, socket)) {
      if (!replaceExisting && !existing.socket.isClosed) {
        socket.close();
        return;
      }
      _evictIdle(existing.socket, close: true);
    }
    socket.clearHandlers();
    socket.onData = (data) {
      if (data is String) {
        try {
          final decoded = jsonDecode(data);
          if (decoded is Map &&
              (decoded['type'] == 'pong' || decoded['type'] == 'warmed')) {
            return;
          }
        } catch (_) {}
      }
      // 空闲通道收到非心跳消息说明服务端状态已偏离，直接淘汰关闭。
      _evictIdle(socket, close: true);
    };
    socket.onError = () => _evictIdle(socket, close: true);
    socket.onDone = () => _evictIdle(socket, close: false);
    final timer = Timer(ttl, () => _evictIdle(socket, close: true));
    _idle[socket.key] = _IdleSocketEntry(socket, timer);
  }

  /// 将仍在服务端 turn 内的通道转入后台 draining 状态（不在 `_idle` 中，不会被新一轮
  /// 误抢）：可选发送 `{"type":"cancel"}`，等待服务端回 `done` 后归还 `_idle`，
  /// 收到 `error` / 断连 / 超时则关闭。
  void drainAndPark(
    _PooledVoiceSocket socket, {
    required Duration drainTimeout,
    required Duration idleTtl,
    required bool sendCancel,
  }) {
    if (socket.isClosed ||
        socket.key.isEmpty ||
        drainTimeout <= Duration.zero) {
      if (sendCancel && !socket.isClosed) {
        try {
          socket.send(jsonEncode({'type': 'cancel'}));
        } catch (_) {}
      }
      socket.close();
      return;
    }
    socket.clearHandlers();
    if (sendCancel) {
      try {
        socket.send(jsonEncode({'type': 'cancel'}));
      } catch (_) {
        socket.close();
        return;
      }
    }

    late final _DrainingSocketEntry entry;
    void finish({required bool canPark}) {
      if (!_draining.remove(entry)) return;
      entry.timer.cancel();
      socket.clearHandlers();
      if (canPark && !socket.isClosed) {
        // 若 draining 期间已有更新的连接入池，保留更新的那条，关掉旧连接。
        park(socket, ttl: idleTtl, replaceExisting: false);
      } else {
        socket.close();
      }
    }

    final timer = Timer(drainTimeout, () => finish(canPark: false));
    entry = _DrainingSocketEntry(socket, timer);
    _draining.add(entry);

    socket.onData = (data) {
      if (data is! String) return;
      try {
        final decoded = jsonDecode(data);
        if (decoded is! Map) return;
        final type = decoded['type'];
        if (type == 'done') {
          finish(canPark: true);
        } else if (type == 'error') {
          finish(canPark: false);
        }
      } catch (_) {}
    };
    socket.onError = () => finish(canPark: false);
    socket.onDone = () => finish(canPark: false);
  }

  void _evictIdle(_PooledVoiceSocket socket, {required bool close}) {
    final entry = _idle[socket.key];
    if (entry != null && identical(entry.socket, socket)) {
      _idle.remove(socket.key);
      entry.timer.cancel();
    }
    if (close) {
      socket.close();
    } else {
      socket.clearHandlers();
    }
  }

  void dispose() {
    _epoch++;
    _prewarming.clear();
    final idleEntries = _idle.values.toList();
    _idle.clear();
    for (final entry in idleEntries) {
      entry.timer.cancel();
      entry.socket.close();
    }
    final drainingEntries = _draining.toList();
    _draining.clear();
    for (final entry in drainingEntries) {
      entry.timer.cancel();
      entry.socket.close();
    }
  }
}

VoiceMicOpener _recorderMicOpener(
  AudioRecorder Function() getRecorder, {
  required bool Function() isPermissionGranted,
  required void Function(bool) setPermissionGranted,
}) {
  return (sampleRate) async {
    final recorder = getRecorder();
    if (!isPermissionGranted()) {
      if (!await recorder.hasPermission()) return null;
      setPermissionGranted(true);
    }
    try {
      final stream = await recorder.startStream(
        RecordConfig(
          encoder: AudioEncoder.pcm16bits,
          numChannels: 1,
          // 默认按 16kHz 开麦（匹配本地 SenseVoice / 火山 / FunASR / Whisper）；
          // 若服务端 ready 要求其他采样率，发送前在客户端线性重采样。
          sampleRate: sampleRate,
          // 听写为单向采集（无同时播音）：关闭 echoCancel / autoGain 避免 iOS
          // 触发 AVAudioEngine.inputNode.setVoiceProcessingEnabled(true)
          // （VoiceProcessingIO 冷启耗时 300-900ms）；Android 侧保留轻量级硬件降噪。
          // iOS AVAudioSession 保持 record_ios 默认管理（见 P2-2 评估：record_ios
          // stop() 本身不会 setActive(false)，且需兼容 VoiceCallService 切换）。
          autoGain: false,
          echoCancel: false,
          noiseSuppress: true,
        ),
      );
      return VoiceMic(
        frames: stream,
        close: () async {
          try {
            await recorder.stop();
          } catch (_) {}
        },
      );
    } catch (_) {
      // 权限被系统撤回或底层开麦异常时清掉缓存，下次重新检查权限。
      setPermissionGranted(false);
      rethrow;
    }
  };
}

class VoiceDictationService extends ChangeNotifier {
  /// 默认开麦采样率（本地 SenseVoice / 火山 / FunASR / Whisper 都是 16kHz）。
  static const int defaultMicSampleRate = 16000;

  /// 等待服务端 `ready` 期间的最大预缓冲字节数：5 秒 × 16kHz × 2B = 160,000B。
  static const int maxPreBufferBytes = 160000;

  /// 默认预缓冲 flush 单帧时长（ms）：200ms @ 16kHz PCM16 = 6400B。
  static const int preBufferFlushChunkMs = 200;

  /// 生产默认实时稳态合包阈值：80ms @ 16kHz PCM16 = 2560B。
  /// iOS AVAudioEngine (~3200B/100ms) 与多数 Android (~2560-4096B) 会直接零拷贝透传；
  /// 仅在底层吐出极碎小包时合并发送，减少小包帧风暴。
  static const int defaultMinLiveChunkBytes = 2560;

  /// 默认热连接空闲保活时长（对齐 Web 的 90s）。
  static const Duration defaultIdleKeepAlive = Duration(seconds: 90);

  /// `cancel()` 或未收 `done` 的 `commit()` 后台等待服务端回 `done` 的超时。
  static const Duration defaultCancelDrainTimeout = Duration(
    milliseconds: 1500,
  );

  /// 进程级共享热连接池（切会话重建 `VoiceDictationService` 后继续 0ms 复用）。
  static final _VoiceWsPool _sharedWsPool = _VoiceWsPool();

  /// 进程级共享 `http.Client`（复用于 readiness / ws-ticket / refine / feedback）。
  static http.Client? _sharedHttpClient;

  /// 进程级共享 `AudioRecorder` 与权限缓存（避免切会话反复建原生实例/查权限）。
  static AudioRecorder? _sharedRecorder;
  static bool _sharedMicPermissionGranted = false;

  /// 获取进程级共享 HTTP 客户端（切勿在单个服务 `dispose()` 中关闭）。
  static http.Client get sharedHttpClient =>
      _sharedHttpClient ??= http.Client();

  static AudioRecorder _getSharedRecorder() =>
      _sharedRecorder ??= AudioRecorder();

  static String _poolKey(String host, String token) => '$host|$token';

  static WebSocketChannel _defaultConnect(Uri uri) =>
      IOWebSocketChannel.connect(
        uri,
        pingInterval: const Duration(seconds: 25),
      );

  /// 后台静默预连 1 条空闲 `/ws/voice` 放入进程级热池，用户在页面点击麦克风时
  /// 直接 0ms 复用。防重入；任意失败静默吞掉不影响 UI。
  static Future<void> prewarm(
    SettingsService settings, {
    @visibleForTesting WsTicketClient? wsTicketClient,
    @visibleForTesting WebSocketChannel Function(Uri)? channelFactory,
    @visibleForTesting Duration idleKeepAlive = defaultIdleKeepAlive,
  }) async {
    final host = settings.host.trim();
    if (host.isEmpty) return;
    final key = _poolKey(settings.host, settings.token);
    if (_sharedWsPool.hasIdle(key)) return;
    final existing = _sharedWsPool.inFlightPrewarm(key);
    if (existing != null) return existing;

    final epoch = _sharedWsPool.epoch;
    final completer = Completer<void>();
    _sharedWsPool.setInFlightPrewarm(key, completer.future);
    try {
      final ticketClient =
          wsTicketClient ?? WsTicketClient(httpClient: sharedHttpClient);
      final authorized = await ticketClient.authorize(
        socketUri: buildMulticcWebSocketUri(
          host: settings.host,
          path: MulticcWsPath.voice,
        ),
        ticketEndpoint: Uri.parse(settings.buildHttpUrl('/api/auth/ws-ticket')),
        accessToken: settings.token,
      );
      if (epoch != _sharedWsPool.epoch || _sharedWsPool.hasIdle(key)) return;

      final connect = channelFactory ?? _defaultConnect;
      final channel = connect(authorized);
      final socket = _PooledVoiceSocket(channel: channel, key: key);
      try {
        await channel.ready.timeout(const Duration(seconds: 10));
      } catch (_) {
        socket.close();
        return;
      }
      if (epoch != _sharedWsPool.epoch ||
          socket.isClosed ||
          _sharedWsPool.hasIdle(key)) {
        socket.close();
        return;
      }
      _sharedWsPool.park(socket, ttl: idleKeepAlive, replaceExisting: false);
    } catch (_) {
      // 预热失败静默吞掉，后续点麦克风照常按需建连。
    } finally {
      _sharedWsPool.clearInFlightPrewarm(key, completer.future);
      if (!completer.isCompleted) completer.complete();
    }
  }

  /// 检查进程级共享池是否存在对应设置的空闲热连接（仅测试使用）。
  @visibleForTesting
  static bool hasSharedWarmChannel(SettingsService settings) =>
      _sharedWsPool.hasIdle(_poolKey(settings.host, settings.token));

  /// 清空进程级共享资源（热池、权限缓存、共享录音器、共享 HTTP 客户端），仅测试使用。
  @visibleForTesting
  static void resetSharedResources() {
    _sharedWsPool.dispose();
    _sharedMicPermissionGranted = false;
    final recorder = _sharedRecorder;
    _sharedRecorder = null;
    if (recorder != null) {
      unawaited(recorder.dispose().catchError((_) {}));
    }
    final client = _sharedHttpClient;
    _sharedHttpClient = null;
    client?.close();
  }

  final SettingsService settings;
  late final WsTicketConnectionGate _auth;
  final WebSocketChannel Function(Uri) _connect;
  late final VoiceMicOpener _openMic;
  final http.Client _http;
  final bool _ownsHttpClient;
  final _VoiceWsPool _pool;
  final bool _ownsPool;

  /// final 变动到发起润色之间的去抖，和 web 的 250ms 一致。
  final Duration refineDebounce;

  /// Codex 能在停顿前返回累计全文，稳定片刻再预润色。
  final Duration partialRefineDebounce;

  /// 点发送后，最多再等这么久让服务端把最后一段落成 final。
  final Duration finalGrace;

  /// Codex 停麦后可能需要重新上传整段音频，等待最后一版转写。
  final Duration codexFinalGrace;

  /// 点发送时如果服务端 `ready` 还没到，最多等这么久让预缓冲刷完再发 stop。
  final Duration readyGrace;

  /// 一轮听写正常结束后，`/ws/voice` 空闲保活的时长；超时自动关闭。
  final Duration idleKeepAlive;

  /// `cancel()` 或未收 `done` 的 `commit()` 等待服务端 `done` 以便回收热连接的超时。
  final Duration cancelDrainTimeout;

  /// 点发送后，最多再等这么久让在途的润色收敛。
  final Duration refineGrace;

  /// 轮询宽限期的粒度。
  final Duration pollInterval;

  /// 实时采集稳态合包阈值（字节，按开麦采样率计；0 表示不合包立即直发）。
  final int minLiveChunkBytes;

  /// 实时稳态合包最大缓冲等待时长，避免短句尾音或停顿产生明显延迟。
  final Duration liveFlushInterval;

  /// 是否在听写过程中自动调用 /api/voice/refine 润色。
  ///
  /// 默认开启（与 Web 端对齐）：收到 `final` 后按 [refineDebounce] 去抖调用
  /// `/api/voice/refine`，实时展示并优先采用润色稿（失败或超时回退原文）；
  /// 听写帧仍会附带 `voiceRaw` 供主模型参考。需要关闭时可显式传 `false`。
  final bool autoRefine;

  VoiceDictationService({
    required this.settings,
    WsTicketClient? wsTicketClient,
    WebSocketChannel Function(Uri)? channelFactory,
    VoiceMicOpener? micOpener,
    http.Client? httpClient,
    this.refineDebounce = const Duration(milliseconds: 250),
    this.partialRefineDebounce = const Duration(milliseconds: 900),
    this.finalGrace = const Duration(milliseconds: 2500),
    this.codexFinalGrace = const Duration(seconds: 10),
    this.readyGrace = const Duration(seconds: 2),
    this.idleKeepAlive = defaultIdleKeepAlive,
    this.cancelDrainTimeout = defaultCancelDrainTimeout,
    this.refineGrace = const Duration(seconds: 3),
    this.pollInterval = const Duration(milliseconds: 80),
    int? minLiveChunkBytes,
    this.liveFlushInterval = const Duration(milliseconds: 80),
    this.autoRefine = true,
    @visibleForTesting bool? useSharedPool,
  }) : _connect = channelFactory ?? _defaultConnect,
       _http =
           httpClient ??
           ((wsTicketClient != null ||
                   channelFactory != null ||
                   micOpener != null)
               ? http.Client()
               : sharedHttpClient),
       _ownsHttpClient =
           httpClient == null &&
           (wsTicketClient != null ||
               channelFactory != null ||
               micOpener != null),
       _pool =
           (useSharedPool ??
               (wsTicketClient == null &&
                   channelFactory == null &&
                   micOpener == null &&
                   httpClient == null))
           ? _sharedWsPool
           : _VoiceWsPool(),
       _ownsPool = !(useSharedPool ??
           (wsTicketClient == null &&
               channelFactory == null &&
               micOpener == null &&
               httpClient == null)),
       minLiveChunkBytes =
           minLiveChunkBytes ??
           (micOpener == null ? defaultMinLiveChunkBytes : 0) {
    _openMic =
        micOpener ??
        _recorderMicOpener(
          _getSharedRecorder,
          isPermissionGranted: () => _sharedMicPermissionGranted,
          setPermissionGranted: (v) => _sharedMicPermissionGranted = v,
        );
    _auth = WsTicketConnectionGate(
      wsTicketClient ?? WsTicketClient(httpClient: _http),
    );
  }

  VoiceDictationState _state = VoiceDictationState.idle;
  VoiceDictationState get state => _state;

  VoiceDictationError _error = VoiceDictationError.none;
  VoiceDictationError get error => _error;

  String _errorDetail = '';
  String get errorDetail => _errorDetail;

  /// 服务端给的机器码（目前只有 `voice_not_ready`：本地模型没装、也没配云端）。
  /// 宿主据此弹「下载离线模型」，而不是退回整段录音让用户白说一遍。
  String _errorCode = '';
  String get errorCode => _errorCode;

  String _rawFinal = '';
  String get rawFinal => _rawFinal;

  String _rawPartial = '';
  String get rawPartial => _rawPartial;

  String _refined = '';
  String get refined => _refined;

  bool get isBusy =>
      _state == VoiceDictationState.starting ||
      _state == VoiceDictationState.listening ||
      _state == VoiceDictationState.finalizing;

  bool get hasText => _rawFinal.trim().isNotEmpty || _rawPartial.trim().isNotEmpty;

  @visibleForTesting
  bool get hasWarmChannel =>
      _pool.hasIdle(_poolKey(settings.host, settings.token));

  @visibleForTesting
  bool get hasDrainingChannel => _pool.drainingCount > 0;

  /// 每次 start/cancel 都换代。所有异步回调都先比对代号，避免上一轮迟到的
  /// ticket、麦克风帧或 WS 消息污染新一轮（和 web HUD 的 generation 守卫同构）。
  int _generation = 0;

  _PooledVoiceSocket? _socket;

  VoiceMic? _mic;
  StreamSubscription<Uint8List>? _micSub;

  // 当前这一轮听写的并行握手与预缓冲状态。
  bool _wsReady = false;
  int _serverSampleRate = defaultMicSampleRate;
  bool _turnDone = false;
  bool _reusedChannelThisTurn = false;
  bool _reconnectedThisTurn = false;
  String _turnProvider = 'auto';
  final List<Uint8List> _preBuffer = <Uint8List>[];
  int _preBufferBytes = 0;
  final List<Uint8List> _liveBuffer = <Uint8List>[];
  int _liveBufferBytes = 0;
  Timer? _liveFlushTimer;
  Completer<bool>? _readyCompleter;
  Completer<void>? _doneCompleter;

  bool _codexTurn = false;
  String get _transcript => (_rawFinal + _rawPartial).trim();
  String _refineSource = '';
  Timer? _refineTimer;
  int _refineSeq = 0;
  Future<void>? _refineInFlight;

  // ── 生命周期 ──────────────────────────────────────────────────────────────

  /// 开麦并开始流式识别。返回是否真的进入了识别状态。
  ///
  /// 开麦（默认 16kHz）与 `/ws/voice` 建连/复用并行执行：麦克风就绪后立刻切到
  /// [VoiceDictationState.listening] 并把 PCM16 帧暂存进 [_preBuffer]，等服务端
  /// `ready` 一到立刻合并分包刷出并无缝切换到直发，消除「准备聆听」卡顿。
  Future<bool> start({String provider = 'auto'}) async {
    if (isBusy) return false;

    final generation = ++_generation;
    _resetTranscript();
    _resetTurnState(provider: provider);
    _setState(VoiceDictationState.starting);

    final micFuture = _openMicForTurn(generation);
    final wsFuture = _setupWsForTurn(generation, provider: provider);
    final results = await Future.wait<bool>([micFuture, wsFuture]);
    if (generation != _generation) return false;
    if (!results[0] || !results[1]) return false;
    return _state != VoiceDictationState.failed;
  }

  /// 停采、刷出残留尾音、催服务端出最后一段 final，并在 [autoRefine] 开启时等润色
  /// 收敛，返回该发出去的文本（有润色稿用润色稿，否则回退原始转写）。
  Future<VoiceDictationResult> commit() async {
    final generation = _generation;
    if (_state != VoiceDictationState.listening &&
        _state != VoiceDictationState.starting) {
      return _snapshot();
    }
    _setState(VoiceDictationState.finalizing);
    await _stopMic();
    if (generation != _generation) return _snapshot();

    // 若用户在服务端 `ready` 到达前就点了提交，先等一小会儿让预缓冲刷出去再发 stop。
    if (!_wsReady) {
      await _waitForReady(generation);
      if (generation != _generation || _state == VoiceDictationState.failed) {
        return _snapshot();
      }
    }

    if (_wsReady && _socket != null) {
      // 停麦后先把稳态实时合包里残留的最后一点音频刷出，再发 stop，绝不丢尾音。
      _flushLiveBuffer();
      try {
        _socket!.send(jsonEncode({'type': 'stop'}));
      } catch (_) {}
    }

    // 用户松手时最后半句往往还在上游，等一小会儿它落成 final / done 再取文本。
    final before = _rawFinal;
    if (!_turnDone && _wsReady && _socket != null) {
      final deadline = DateTime.now().add(_codexTurn ? codexFinalGrace : finalGrace);
      while (!_turnDone && DateTime.now().isBefore(deadline)) {
        final remaining = deadline.difference(DateTime.now());
        if (remaining <= Duration.zero) break;
        final step = remaining < pollInterval ? remaining : pollInterval;
        final doneFuture = _doneCompleter?.future;
        if (doneFuture != null) {
          await Future.any<void>([
            doneFuture,
            Future<void>.delayed(step),
          ]);
        } else {
          await Future<void>.delayed(step);
        }
        if (generation != _generation || _state == VoiceDictationState.failed) {
          return _snapshot();
        }
        if (_turnDone || (!_codexTurn && _rawFinal != before)) break;
      }
    }

    // 去抖还没到点就立刻跑一次；已经在跑就等它，超时按现有结果发。
    if (autoRefine) {
      final raw = _transcript;
      if (_refineTimer != null || raw != _refineSource) {
        _refineTimer?.cancel();
        _refineTimer = null;
        if (raw.isNotEmpty) {
          try {
            await _runRefine(generation, raw).timeout(refineGrace);
          } catch (_) {}
        }
      } else if (_refineInFlight != null) {
        try {
          await _refineInFlight!.timeout(refineGrace);
        } catch (_) {}
      }
    }
    if (generation != _generation || _state == VoiceDictationState.failed) {
      return _snapshot();
    }

    final result = _snapshot();
    final socket = _socket;
    if (_wsReady && socket != null && !socket.isClosed) {
      if (_turnDone) {
        // 服务端已明确回 done，外层循环空闲，可立即归还热池复用。
        _detachSocketOnly();
        _cleanupTurnWithoutSocket();
        _pool.park(socket, ttl: idleKeepAlive);
      } else {
        // 仅收到 final 或超时，服务端尚未回 done：绝不能直接放回热池（防下一轮
        // start 被旧 turn 内层循环丢弃），转入 draining 等 done 到达后再入池。
        _detachSocketOnly();
        _cleanupTurnWithoutSocket();
        _pool.drainAndPark(
          socket,
          drainTimeout: cancelDrainTimeout,
          idleTtl: idleKeepAlive,
          sendCancel: false,
        );
      }
    } else {
      _teardown();
    }
    _setState(VoiceDictationState.done);
    return result;
  }

  /// 放弃这一轮：停麦、清空文本；若当前连接仍有效则发 `cancel` 并在后台等待服务端
  /// 回 `done` 后归还热池（期间处于 draining 状态，不会被新一轮误抢，超时自动关闭）。
  void cancel() {
    _generation++;
    final socket = _socket;
    if (socket != null && !socket.isClosed) {
      _detachSocketOnly();
      _cleanupTurnWithoutSocket();
      _pool.drainAndPark(
        socket,
        drainTimeout: cancelDrainTimeout,
        idleTtl: idleKeepAlive,
        sendCancel: true,
      );
    } else {
      _teardown();
    }
    _resetTranscript();
    _setState(VoiceDictationState.idle);
  }

  /// 把「识别原文 / 润色稿 / 用户最终发出的文本」回传给服务端做润色质量评估与
  /// 词表学习。纯旁路，失败不影响已经发出去的消息。
  ///
  /// 用户最终发出文本与当前展示稿一致（未改字）时没有可学差异，跳过不发；
  /// 若用户把润色稿改回原文或改了字，则照常上报。
  void reportFeedback(VoiceDictationResult result, {String? userFinal}) {
    final raw = result.raw.trim();
    if (raw.isEmpty) return;
    final refined = result.refined.trim();
    final finalText = (userFinal ?? result.text).trim();
    if (finalText.isEmpty) return;
    if (refined.isEmpty ? finalText == raw : finalText == refined) return;
    final headers = <String, String>{'Content-Type': 'application/json'};
    if (settings.token.isNotEmpty) headers['X-Access-Token'] = settings.token;
    _http
        .post(
          Uri.parse(settings.buildHttpUrl('/api/voice/feedback')),
          headers: headers,
          body: jsonEncode({
            'raw': raw,
            'refined': result.refined,
            'userFinal': finalText,
          }),
        )
        .catchError((_) => http.Response('', 599));
  }

  @override
  void dispose() {
    _generation++;
    _teardown();
    if (_ownsPool) {
      _pool.dispose();
    }
    if (_ownsHttpClient) {
      _http.close();
    }
    super.dispose();
  }

  // ── 并行开麦与 WS 建连 / 复用 ─────────────────────────────────────────────

  Future<bool> _openMicForTurn(int generation) async {
    VoiceMic? mic;
    try {
      mic = await _openMic(defaultMicSampleRate);
    } catch (_) {
      mic = null;
    }
    if (generation != _generation ||
        _state == VoiceDictationState.failed ||
        _state == VoiceDictationState.idle ||
        _state == VoiceDictationState.done ||
        _state == VoiceDictationState.finalizing) {
      await mic?.close();
      return false;
    }
    if (mic == null) {
      _fail(VoiceDictationError.microphone);
      return false;
    }
    _mic = mic;
    _micSub = mic.frames.listen(
      (chunk) => _onMicChunk(generation, chunk),
      onError: (_) {},
    );
    if (_state == VoiceDictationState.starting) {
      _setState(VoiceDictationState.listening);
    }
    return true;
  }

  void _attachSocket(_PooledVoiceSocket socket) {
    _socket = socket;
    socket.onData = (data) => _onSocketMessage(socket, data);
    socket.onError = () => _onSocketGone(socket, failed: true);
    socket.onDone = () => _onSocketGone(socket, failed: false);
  }

  Future<bool> _setupWsForTurn(
    int generation, {
    required String provider,
  }) async {
    final key = _poolKey(settings.host, settings.token);
    if (_socket != null) {
      _closeSocketOnly();
    }
    _pool.evictOthers(keepKey: key);

    final pooled = _pool.take(key);
    if (pooled != null) {
      _attachSocket(pooled);
      _reusedChannelThisTurn = true;
      _reconnectedThisTurn = false;
      try {
        pooled.send(
          jsonEncode({
            'type': 'start',
            'provider': provider,
            'lang': settings.lang,
          }),
        );
        return true;
      } catch (_) {
        // 保活通道已失效：清掉旧连接，透明重连一次。
        _closeSocketOnly();
        _reusedChannelThisTurn = false;
        _reconnectedThisTurn = true;
        return _connectFreshWs(generation, provider: provider);
      }
    }
    _reusedChannelThisTurn = false;
    _reconnectedThisTurn = false;
    return _connectFreshWs(generation, provider: provider);
  }

  Future<bool> _connectFreshWs(
    int generation, {
    required String provider,
  }) async {
    final host = settings.host;
    final token = settings.token;
    final key = _poolKey(host, token);
    final Uri authorized;
    try {
      final attempt = _auth.begin(
        socketUri: buildMulticcWebSocketUri(
          host: host,
          path: MulticcWsPath.voice,
        ),
        ticketEndpoint: Uri.parse(settings.buildHttpUrl('/api/auth/ws-ticket')),
        accessToken: token,
      );
      authorized = await attempt.authorizedUri;
      if (!attempt.isCurrent ||
          generation != _generation ||
          _state == VoiceDictationState.failed) {
        return false;
      }
    } catch (_) {
      if (generation == _generation && _state != VoiceDictationState.failed) {
        _fail(VoiceDictationError.connect);
      }
      return false;
    }

    final WebSocketChannel channel;
    try {
      channel = _connect(authorized);
    } catch (_) {
      if (generation == _generation && _state != VoiceDictationState.failed) {
        _fail(VoiceDictationError.connect);
      }
      return false;
    }
    if (generation != _generation || _state == VoiceDictationState.failed) {
      try {
        channel.sink.close();
      } catch (_) {}
      return false;
    }
    final socket = _PooledVoiceSocket(channel: channel, key: key);
    _attachSocket(socket);
    try {
      socket.send(
        jsonEncode({
          'type': 'start',
          'provider': provider,
          'lang': settings.lang,
        }),
      );
    } catch (_) {
      if (generation == _generation && _state != VoiceDictationState.failed) {
        _fail(VoiceDictationError.connect);
      }
      return false;
    }
    return true;
  }

  void _onMicChunk(int generation, Uint8List chunk) {
    if (generation != _generation || chunk.isEmpty) return;
    if (_wsReady) {
      _enqueueLiveChunk(chunk);
      return;
    }
    // 服务端 ready 尚未到达：先写入预缓冲（上限 5s = 160,000B），防止内存无限增长。
    _preBuffer.add(chunk);
    _preBufferBytes += chunk.length;
    while (_preBufferBytes > maxPreBufferBytes && _preBuffer.length > 1) {
      final dropped = _preBuffer.removeAt(0);
      _preBufferBytes -= dropped.length;
    }
    if (_preBufferBytes > maxPreBufferBytes && _preBuffer.length == 1) {
      final only = _preBuffer.first;
      // 保持 PCM16LE 的 2 字节对齐。
      final excess = (only.length - maxPreBufferBytes + 1) & ~1;
      if (excess > 0 && excess < only.length) {
        _preBuffer[0] = Uint8List.sublistView(only, excess);
        _preBufferBytes = _preBuffer[0].length;
      }
    }
  }

  void _enqueueLiveChunk(Uint8List chunk) {
    if (minLiveChunkBytes <= 0) {
      _sendPcmChunk(chunk);
      return;
    }
    if (_liveBuffer.isEmpty && chunk.length >= minLiveChunkBytes) {
      _sendPcmChunk(chunk);
      return;
    }
    _liveBuffer.add(chunk);
    _liveBufferBytes += chunk.length;
    if (_liveBufferBytes >= minLiveChunkBytes) {
      _flushLiveBuffer();
    } else {
      _liveFlushTimer ??= Timer(liveFlushInterval, _flushLiveBuffer);
    }
  }

  void _flushLiveBuffer() {
    _liveFlushTimer?.cancel();
    _liveFlushTimer = null;
    if (_liveBuffer.isEmpty) return;
    final merged = _concatBytes(_liveBuffer, _liveBufferBytes);
    _liveBuffer.clear();
    _liveBufferBytes = 0;
    if (_wsReady && _socket != null) {
      _sendPcmChunk(merged);
    }
  }

  void _clearLiveBuffer() {
    _liveFlushTimer?.cancel();
    _liveFlushTimer = null;
    _liveBuffer.clear();
    _liveBufferBytes = 0;
  }

  void _sendPcmChunk(Uint8List chunk) {
    final socket = _socket;
    if (socket == null || socket.isClosed || chunk.isEmpty) return;
    final payload = _serverSampleRate == defaultMicSampleRate
        ? chunk
        : resamplePcm16Le(chunk, defaultMicSampleRate, _serverSampleRate);
    if (payload.isEmpty) return;
    try {
      socket.send(payload);
    } catch (_) {}
  }

  void _sendRawBytes(Uint8List payload) {
    final socket = _socket;
    if (socket == null || socket.isClosed || payload.isEmpty) return;
    try {
      socket.send(payload);
    } catch (_) {}
  }

  Future<bool> _waitForReady(int generation) async {
    if (_wsReady) return true;
    final completer = _readyCompleter;
    if (completer == null) return false;
    try {
      final ok = await completer.future.timeout(
        readyGrace,
        onTimeout: () => false,
      );
      return ok && generation == _generation && _wsReady;
    } catch (_) {
      return false;
    }
  }

  // ── WS 消息 ───────────────────────────────────────────────────────────────

  void _onSocketMessage(_PooledVoiceSocket socket, dynamic data) {
    if (!identical(socket, _socket) || data is! String) return;
    if (_state == VoiceDictationState.idle ||
        _state == VoiceDictationState.done ||
        _state == VoiceDictationState.failed) {
      return;
    }
    final generation = _generation;
    Map<String, dynamic> msg;
    try {
      final decoded = jsonDecode(data);
      if (decoded is! Map) return;
      msg = Map<String, dynamic>.from(decoded);
    } catch (_) {
      return;
    }
    switch (msg['type']) {
      case 'ready':
        _onReady(generation, msg);
        break;
      case 'partial':
        final full = (msg['text'] ?? '').toString();
        // text 是累计全文；只把「超出已定稿部分」当作待定的灰字。
        // Codex 可能重写前半句，不能把整句再接在旧定稿后。
        if (!full.startsWith(_rawFinal)) _rawFinal = '';
        _rawPartial = full.substring(_rawFinal.length);
        if (autoRefine) _scheduleRefine(generation, partial: true);
        notifyListeners();
        break;
      case 'final':
        _rawFinal = (msg['text'] ?? '').toString();
        _rawPartial = '';
        if (autoRefine) _scheduleRefine(generation);
        notifyListeners();
        break;
      case 'done':
        final text = (msg['text'] ?? '').toString();
        if (text.isNotEmpty) {
          _rawFinal = text;
          _rawPartial = '';
          if (autoRefine) _scheduleRefine(generation);
          notifyListeners();
        }
        _turnDone = true;
        _completeDone();
        break;
      case 'error':
        _fail(
          VoiceDictationError.asr,
          detail: (msg['message'] ?? '').toString(),
          code: (msg['code'] ?? '').toString(),
        );
        break;
    }
  }

  void _onReady(int generation, Map<String, dynamic> msg) {
    if (generation != _generation) return;
    _codexTurn = (msg['provider'] ?? _turnProvider) == 'codex';
    final rate = msg['sampleRate'];
    final parsed = rate is int ? rate : int.tryParse('$rate');
    _serverSampleRate = (parsed != null && parsed > 0)
        ? parsed
        : defaultMicSampleRate;
    _wsReady = true;
    if (_preBuffer.isNotEmpty) {
      final merged = _concatBytes(_preBuffer, _preBufferBytes);
      _preBuffer.clear();
      _preBufferBytes = 0;
      final payload = _serverSampleRate == defaultMicSampleRate
          ? merged
          : resamplePcm16Le(merged, defaultMicSampleRate, _serverSampleRate);
      // 按 200ms 分包发送（16kHz = 6400B；不同采样率按比例计算，始终保持 2B 对齐），
      // 避免把数十个碎片帧一次性灌给 WebSocket 造成刷包风暴。
      var chunkBytes =
          (_serverSampleRate * 2 * preBufferFlushChunkMs) ~/ 1000;
      if (chunkBytes < 2) chunkBytes = 2;
      chunkBytes &= ~1;
      if (payload.length <= chunkBytes) {
        if (generation != _generation) return;
        _sendRawBytes(payload);
      } else {
        for (var off = 0; off < payload.length; off += chunkBytes) {
          if (generation != _generation) return;
          final end = off + chunkBytes < payload.length
              ? off + chunkBytes
              : payload.length;
          _sendRawBytes(Uint8List.sublistView(payload, off, end));
        }
      }
    }
    _completeReady(true);
    if (_state == VoiceDictationState.starting && _mic != null) {
      _setState(VoiceDictationState.listening);
    }
  }

  void _onSocketGone(_PooledVoiceSocket socket, {required bool failed}) {
    if (!identical(socket, _socket)) return;
    _closeSocketOnly();

    // 空闲期间服务端断开：静默回收，下一轮重新建连。
    if (_state == VoiceDictationState.idle ||
        _state == VoiceDictationState.done ||
        _state == VoiceDictationState.failed) {
      return;
    }

    // 还没收到 ready：如果是复用保活连接时遇到半开/已关 socket，透明重连一次。
    if (!_wsReady) {
      if (_reusedChannelThisTurn && !_reconnectedThisTurn) {
        _reusedChannelThisTurn = false;
        _reconnectedThisTurn = true;
        unawaited(_connectFreshWs(_generation, provider: _turnProvider));
        return;
      }
      _fail(VoiceDictationError.connect);
      return;
    }

    // commit() 期间 socket 正常关闭是预期路径，立即唤醒等待不再空等 finalGrace。
    if (_state == VoiceDictationState.finalizing) {
      _turnDone = true;
      _completeDone();
      return;
    }

    if (_state == VoiceDictationState.listening && failed) {
      _fail(VoiceDictationError.connect);
    }
  }

  // ── 润色 ──────────────────────────────────────────────────────────────────

  void _scheduleRefine(int generation, {bool partial = false}) {
    final raw = _transcript;
    if (raw != _refineSource) {
      // 在新文本到达时立即作废旧响应，避免去抖期间旧稿覆盖末句。
      _refineSeq++;
      _refined = '';
      _refineInFlight = null;
      _refineTimer?.cancel();
      _refineTimer = null;
      _refineSource = raw;
    }
    if (raw.isEmpty || _refined.isNotEmpty || _refineInFlight != null) return;
    if (partial && (!_codexTurn || _refineTimer != null)) return;
    _refineTimer?.cancel();
    _refineTimer = Timer(partial ? partialRefineDebounce : refineDebounce, () {
      _refineTimer = null;
      _runRefine(generation, raw);
    });
  }

  Future<void> _runRefine(int generation, String raw) {
    _refineSource = raw;
    final seq = ++_refineSeq;
    final headers = <String, String>{'Content-Type': 'application/json'};
    if (settings.token.isNotEmpty) headers['X-Access-Token'] = settings.token;
    final pending = () async {
      try {
        final res = await _http.post(
          Uri.parse(settings.buildHttpUrl('/api/voice/refine')),
          headers: headers,
          body: jsonEncode({'raw': raw}),
        );
        // 迟到的润色不能盖掉更新的一版，也不能污染下一轮听写。
        if (seq != _refineSeq || generation != _generation || !isBusy) return;
        if (res.statusCode != 200) return;
        final data = jsonDecode(utf8.decode(res.bodyBytes));
        if (data is! Map || data['ok'] != true) return;
        final text = (data['text'] ?? '').toString().trim();
        if (text.isEmpty) return;
        _refined = text;
        notifyListeners();
      } catch (_) {
        // 润色是锦上添花，失败就用原文发。
      }
    }();
    _refineInFlight = pending;
    pending.whenComplete(() {
      if (identical(_refineInFlight, pending)) _refineInFlight = null;
    });
    return pending;
  }

  // ── 内部状态 ──────────────────────────────────────────────────────────────

  VoiceDictationResult _snapshot() {
    final raw = _transcript;
    final refined = raw == _refineSource ? _refined.trim() : '';
    return VoiceDictationResult(
      raw: raw,
      refined: refined,
      text: refined.isNotEmpty ? refined : raw,
    );
  }

  void _resetTranscript() {
    _rawFinal = '';
    _rawPartial = '';
    _refined = '';
    _refineSource = '';
    _error = VoiceDictationError.none;
    _errorDetail = '';
    _errorCode = '';
    _refineSeq++;
    _refineTimer?.cancel();
    _refineTimer = null;
    _refineInFlight = null;
  }

  void _resetTurnState({required String provider}) {
    _completeReady(false);
    _completeDone();
    _wsReady = false;
    _serverSampleRate = defaultMicSampleRate;
    _turnDone = false;
    _reusedChannelThisTurn = false;
    _reconnectedThisTurn = false;
    _turnProvider = provider;
    _codexTurn = provider == 'codex';
    _preBuffer.clear();
    _preBufferBytes = 0;
    _clearLiveBuffer();
    _readyCompleter = Completer<bool>();
    _doneCompleter = Completer<void>();
  }

  void _completeReady(bool ok) {
    final c = _readyCompleter;
    if (c != null && !c.isCompleted) {
      c.complete(ok);
    }
  }

  void _completeDone() {
    final c = _doneCompleter;
    if (c != null && !c.isCompleted) {
      c.complete();
    }
  }

  void _setState(VoiceDictationState next) {
    if (_state == next) return;
    _state = next;
    notifyListeners();
  }

  void _fail(VoiceDictationError reason, {String detail = '', String code = ''}) {
    _error = reason;
    _errorDetail = detail;
    _errorCode = code;
    _teardown();
    _state = VoiceDictationState.failed;
    notifyListeners();
  }

  Future<void> _stopMic() async {
    final sub = _micSub;
    final mic = _mic;
    _micSub = null;
    _mic = null;
    await sub?.cancel();
    await mic?.close();
  }

  void _cleanupTurnWithoutSocket() {
    _refineTimer?.cancel();
    _refineTimer = null;
    _auth.invalidate();
    _preBuffer.clear();
    _preBufferBytes = 0;
    _clearLiveBuffer();
    _completeReady(false);
    _completeDone();
    _wsReady = false;
    _turnDone = false;
    _reusedChannelThisTurn = false;
    _reconnectedThisTurn = false;
    final sub = _micSub;
    final mic = _mic;
    _micSub = null;
    _mic = null;
    sub?.cancel();
    mic?.close();
  }

  void _teardown() {
    _cleanupTurnWithoutSocket();
    _closeSocketOnly();
  }

  void _detachSocketOnly() {
    final socket = _socket;
    _socket = null;
    socket?.clearHandlers();
  }

  void _closeSocketOnly() {
    final socket = _socket;
    _socket = null;
    socket?.close();
  }
}
