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

VoiceMicOpener _recorderMicOpener(AudioRecorder recorder) {
  var permissionGranted = false;
  return (sampleRate) async {
    if (!permissionGranted) {
      if (!await recorder.hasPermission()) return null;
      permissionGranted = true;
    }
    try {
      final stream = await recorder.startStream(
        RecordConfig(
          encoder: AudioEncoder.pcm16bits,
          numChannels: 1,
          // 默认按 16kHz 开麦（匹配本地 SenseVoice / 火山 / FunASR / Whisper）；
          // 若服务端 ready 要求其他采样率，发送前在客户端线性重采样。
          sampleRate: sampleRate,
          autoGain: true,
          echoCancel: true,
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
      permissionGranted = false;
      rethrow;
    }
  };
}

class VoiceDictationService extends ChangeNotifier {
  /// 默认开麦采样率（本地 SenseVoice / 火山 / FunASR / Whisper 都是 16kHz）。
  static const int defaultMicSampleRate = 16000;

  /// 等待服务端 `ready` 期间的最大预缓冲字节数：5 秒 × 16kHz × 2B = 160,000B。
  static const int maxPreBufferBytes = 160000;

  final SettingsService settings;
  late final WsTicketConnectionGate _auth;
  final WebSocketChannel Function(Uri) _connect;
  late final VoiceMicOpener _openMic;
  final http.Client _http;
  final bool _ownsHttpClient;
  final AudioRecorder? _ownedRecorder;

  /// final 变动到发起润色之间的去抖，和 web 的 250ms 一致。
  final Duration refineDebounce;

  /// 点发送后，最多再等这么久让服务端把最后一段落成 final。
  final Duration finalGrace;

  /// 点发送时如果服务端 `ready` 还没到，最多等这么久让预缓冲刷完再发 stop。
  final Duration readyGrace;

  /// 一轮听写正常结束后，`/ws/voice` 空闲保活的时长；超时自动关闭。
  final Duration idleKeepAlive;

  /// 点发送后，最多再等这么久让在途的润色收敛。
  final Duration refineGrace;

  /// 轮询宽限期的粒度。
  final Duration pollInterval;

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
    this.finalGrace = const Duration(milliseconds: 2500),
    this.readyGrace = const Duration(seconds: 2),
    this.idleKeepAlive = const Duration(seconds: 90),
    this.refineGrace = const Duration(seconds: 3),
    this.pollInterval = const Duration(milliseconds: 80),
    this.autoRefine = true,
  }) : _connect = channelFactory ?? WebSocketChannel.connect,
       _ownedRecorder = micOpener == null ? AudioRecorder() : null,
       _http = httpClient ?? http.Client(),
       _ownsHttpClient = httpClient == null {
    _openMic = micOpener ?? _recorderMicOpener(_ownedRecorder!);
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
  bool get hasWarmChannel => _channel != null;

  /// 每次 start/cancel 都换代。所有异步回调都先比对代号，避免上一轮迟到的
  /// ticket、麦克风帧或 WS 消息污染新一轮（和 web HUD 的 generation 守卫同构）。
  int _generation = 0;

  WebSocketChannel? _channel;
  StreamSubscription<dynamic>? _wsSub;
  String? _channelHost;
  String? _channelToken;
  Timer? _idleCloseTimer;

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
  Completer<bool>? _readyCompleter;
  Completer<void>? _doneCompleter;

  Timer? _refineTimer;
  int _refineSeq = 0;
  Future<void>? _refineInFlight;

  // ── 生命周期 ──────────────────────────────────────────────────────────────

  /// 开麦并开始流式识别。返回是否真的进入了识别状态；false 时调用方应回退到
  /// 旧的整段上传流程。
  ///
  /// 开麦（默认 16kHz）与 `/ws/voice` 建连/复用并行执行：麦克风就绪后立刻切到
  /// [VoiceDictationState.listening] 并把 PCM16 帧暂存进 [_preBuffer]，等服务端
  /// `ready` 一到立刻刷出并无缝切换到直发，消除「准备聆听」卡顿。
  Future<bool> start({String provider = 'auto'}) async {
    if (isBusy) return false;
    _idleCloseTimer?.cancel();
    _idleCloseTimer = null;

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

  /// 停采、催服务端出最后一段 final，并在 [autoRefine] 开启时等润色收敛，
  /// 返回该发出去的文本（有润色稿用润色稿，否则回退原始转写）。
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

    if (_wsReady && _channel != null) {
      try {
        _channel!.sink.add(jsonEncode({'type': 'stop'}));
      } catch (_) {}
    }

    // 用户松手时最后半句往往还在上游，等一小会儿它落成 final / done 再取文本。
    final before = _rawFinal;
    if (!_turnDone && _wsReady && _channel != null) {
      final deadline = DateTime.now().add(finalGrace);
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
        if (_turnDone || _rawFinal != before) break;
      }
    }

    // 去抖还没到点就立刻跑一次；已经在跑就等它，超时按现有结果发。
    if (autoRefine) {
      if (_refineTimer != null) {
        _refineTimer!.cancel();
        _refineTimer = null;
        final raw = _rawFinal.trim();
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
    final canKeepWarm =
        _wsReady && _channel != null && (_turnDone || _rawFinal != before);
    if (canKeepWarm) {
      _parkChannelForReuse();
    } else {
      _teardown();
    }
    _setState(VoiceDictationState.done);
    return result;
  }

  /// 放弃这一轮：停麦、断开、清空文本。
  void cancel() {
    _generation++;
    _teardown();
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
    _ownedRecorder?.dispose();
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

  Future<bool> _setupWsForTurn(
    int generation, {
    required String provider,
  }) async {
    final host = settings.host;
    final token = settings.token;
    final existing = _channel;
    if (existing != null && _channelHost == host && _channelToken == token) {
      _reusedChannelThisTurn = true;
      _reconnectedThisTurn = false;
      try {
        existing.sink.add(
          jsonEncode({
            'type': 'start',
            'provider': provider,
            'lang': settings.lang,
          }),
        );
        return true;
      } catch (_) {
        // 保活通道已失效：清掉旧连接，透明重连一次。
        _closeChannelOnly();
        _reusedChannelThisTurn = false;
        _reconnectedThisTurn = true;
        return _connectFreshWs(generation, provider: provider);
      }
    }
    if (existing != null) {
      _closeChannelOnly();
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
      _closeChannel(channel);
      return false;
    }
    _channel = channel;
    _channelHost = host;
    _channelToken = token;
    _wsSub = channel.stream.listen(
      (data) => _onChannelMessage(channel, data),
      onError: (_) => _onChannelGone(channel, failed: true),
      onDone: () => _onChannelGone(channel, failed: false),
      cancelOnError: true,
    );
    try {
      channel.sink.add(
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
      _sendPcmChunk(chunk);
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

  void _sendPcmChunk(Uint8List chunk) {
    final channel = _channel;
    if (channel == null || chunk.isEmpty) return;
    final payload = _serverSampleRate == defaultMicSampleRate
        ? chunk
        : resamplePcm16Le(chunk, defaultMicSampleRate, _serverSampleRate);
    if (payload.isEmpty) return;
    try {
      channel.sink.add(payload);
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

  void _onChannelMessage(WebSocketChannel channel, dynamic data) {
    if (!identical(channel, _channel) || data is! String) return;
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
        _rawPartial = full.startsWith(_rawFinal)
            ? full.substring(_rawFinal.length)
            : full;
        notifyListeners();
        break;
      case 'final':
        _rawFinal = (msg['text'] ?? '').toString();
        _rawPartial = '';
        notifyListeners();
        // 收到定稿后按去抖触发自动润色（默认开启，与 Web 端对齐）。
        if (autoRefine) _scheduleRefine(generation);
        break;
      case 'done':
        final text = (msg['text'] ?? '').toString();
        if (text.isNotEmpty) {
          _rawFinal = text;
          _rawPartial = '';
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
    final rate = msg['sampleRate'];
    final parsed = rate is int ? rate : int.tryParse('$rate');
    _serverSampleRate = (parsed != null && parsed > 0)
        ? parsed
        : defaultMicSampleRate;
    _wsReady = true;
    if (_preBuffer.isNotEmpty) {
      final pending = List<Uint8List>.of(_preBuffer);
      _preBuffer.clear();
      _preBufferBytes = 0;
      for (final chunk in pending) {
        if (generation != _generation) return;
        _sendPcmChunk(chunk);
      }
    }
    _completeReady(true);
    if (_state == VoiceDictationState.starting && _mic != null) {
      _setState(VoiceDictationState.listening);
    }
  }

  void _onChannelGone(WebSocketChannel channel, {required bool failed}) {
    if (!identical(channel, _channel)) return;
    _closeChannelOnly();

    // 空闲保活期间服务端断开：静默回收，下一轮重新建连。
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

  void _scheduleRefine(int generation) {
    _refineTimer?.cancel();
    final raw = _rawFinal.trim();
    if (raw.isEmpty) return;
    _refineTimer = Timer(refineDebounce, () {
      _refineTimer = null;
      _runRefine(generation, raw);
    });
  }

  Future<void> _runRefine(int generation, String raw) {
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
        if (seq != _refineSeq || generation != _generation) return;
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
    final raw = (_rawFinal.trim().isEmpty ? _rawPartial : _rawFinal).trim();
    final refined = _refined.trim();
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
    _preBuffer.clear();
    _preBufferBytes = 0;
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

  void _parkChannelForReuse() {
    _refineTimer?.cancel();
    _refineTimer = null;
    _auth.invalidate();
    _preBuffer.clear();
    _preBufferBytes = 0;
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
    _idleCloseTimer?.cancel();
    _idleCloseTimer = Timer(idleKeepAlive, _closeChannelOnly);
  }

  void _teardown() {
    _refineTimer?.cancel();
    _refineTimer = null;
    _auth.invalidate();
    _preBuffer.clear();
    _preBufferBytes = 0;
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
    _closeChannelOnly();
  }

  void _closeChannelOnly() {
    _idleCloseTimer?.cancel();
    _idleCloseTimer = null;
    final wsSub = _wsSub;
    final channel = _channel;
    _wsSub = null;
    _channel = null;
    _channelHost = null;
    _channelToken = null;
    wsSub?.cancel();
    _closeChannel(channel);
  }

  void _closeChannel(WebSocketChannel? channel) {
    if (channel == null) return;
    try {
      channel.sink.close();
    } catch (_) {}
  }
}
