import 'dart:async';
import 'dart:convert';
import 'dart:math' as math;

import 'package:audio_session/audio_session.dart';
import 'package:flutter/foundation.dart';
import 'package:http/http.dart' as http;
import 'package:just_audio/just_audio.dart';
import 'package:record/record.dart';
import 'package:web_socket_channel/web_socket_channel.dart';

import 'settings_service.dart';
import 'ws_ticket_service.dart';

enum SkydiveSessionState { standby, connecting, active, error }

class SkydiveBinaryFrame {
  const SkydiveBinaryFrame({
    required this.kind,
    required this.codec,
    required this.genId,
    required this.seq,
    required this.pcm,
  });

  final int kind;
  final int codec;
  final int genId;
  final int seq;
  final Uint8List pcm;

  static Uint8List encode({
    required int kind,
    required int codec,
    int genId = 0,
    required int seq,
    required Uint8List pcm,
  }) {
    final bytes = Uint8List(8 + pcm.length);
    bytes[0] = kind & 0xff;
    bytes[1] = codec & 0xff;
    bytes[2] = (genId >> 8) & 0xff;
    bytes[3] = genId & 0xff;
    bytes[4] = (seq >> 24) & 0xff;
    bytes[5] = (seq >> 16) & 0xff;
    bytes[6] = (seq >> 8) & 0xff;
    bytes[7] = seq & 0xff;
    bytes.setRange(8, bytes.length, pcm);
    return bytes;
  }

  static SkydiveBinaryFrame? decode(Uint8List bytes) {
    if (bytes.length < 8) return null;
    final seq =
        (bytes[4] << 24) | (bytes[5] << 16) | (bytes[6] << 8) | bytes[7];
    return SkydiveBinaryFrame(
      kind: bytes[0],
      codec: bytes[1],
      genId: (bytes[2] << 8) | bytes[3],
      seq: seq,
      pcm: Uint8List.sublistView(bytes, 8),
    );
  }
}

class SkydivePreRollBuffer {
  SkydivePreRollBuffer({this.maxBytes = 19200});

  final int maxBytes;
  final List<int> _bytes = <int>[];

  int get length => _bytes.length;
  void clear() => _bytes.clear();

  void add(Uint8List bytes) {
    _bytes.addAll(bytes);
    if (_bytes.length > maxBytes) {
      _bytes.removeRange(0, _bytes.length - maxBytes);
    }
  }

  Uint8List drain({int? maxBytes}) {
    final count = math.min(maxBytes ?? _bytes.length, _bytes.length);
    final start = _bytes.length - count;
    final result = Uint8List.fromList(_bytes.sublist(start));
    _bytes.clear();
    return result;
  }
}

class SkydiveGenerationFilter {
  int _cutGenId = -1;

  int get cutGenId => _cutGenId;
  void reset() => _cutGenId = -1;
  void cut(int genId) => _cutGenId = genId;
  bool accepts(int genId) => genId > _cutGenId;
}

class SkydiveConfig {
  const SkydiveConfig({
    this.omniProvider = 'dashscope',
    this.omniModel = '',
    this.voice = '',
    this.groundingMode = 'follow_omni',
    this.groundingModel = '',
    this.groundingBaseUrl = '',
    this.idleDisconnectSec = 45,
    this.framePolicy = 'dirty_1fps',
    this.maxContinuousMinutes = 30,
    this.confirmHighRisk = true,
    this.dashscopeKeyConfigured = false,
    this.volcRealtimeConfigured = false,
    this.groundingKeyConfigured = false,
    this.lastVerifiedAt = '',
  });

  final String omniProvider;
  final String omniModel;
  final String voice;
  final String groundingMode;
  final String groundingModel;
  final String groundingBaseUrl;
  final int idleDisconnectSec;
  final String framePolicy;
  final int maxContinuousMinutes;
  final bool confirmHighRisk;
  final bool dashscopeKeyConfigured;
  final bool volcRealtimeConfigured;
  final bool groundingKeyConfigured;
  final String lastVerifiedAt;

  factory SkydiveConfig.fromJson(dynamic raw) {
    final outer = raw is Map ? raw : const <String, dynamic>{};
    final map = outer['config'] is Map ? outer['config'] as Map : outer;
    return SkydiveConfig(
      omniProvider: map['omniProvider']?.toString() ?? 'dashscope',
      omniModel: map['omniModel']?.toString() ?? '',
      voice: map['voice']?.toString() ?? '',
      groundingMode: map['groundingMode']?.toString() ?? 'follow_omni',
      groundingModel: map['groundingModel']?.toString() ?? '',
      groundingBaseUrl: map['groundingBaseUrl']?.toString() ?? '',
      idleDisconnectSec: (map['idleDisconnectSec'] as num?)?.toInt() ?? 45,
      framePolicy: map['framePolicy']?.toString() ?? 'dirty_1fps',
      maxContinuousMinutes:
          (map['maxContinuousMinutes'] as num?)?.toInt() ?? 30,
      confirmHighRisk: map['confirmHighRisk'] is bool
          ? map['confirmHighRisk'] as bool
          : true,
      dashscopeKeyConfigured: map['dashscopeKeyConfigured'] == true,
      volcRealtimeConfigured: map['volcRealtimeConfigured'] == true,
      groundingKeyConfigured: map['groundingKeyConfigured'] == true,
      lastVerifiedAt: map['lastVerifiedAt']?.toString() ?? '',
    );
  }

  Map<String, dynamic> toJson() => {
    'omniProvider': omniProvider,
    'omniModel': omniModel,
    'voice': voice,
    'groundingMode': groundingMode,
    'groundingModel': groundingModel,
    'groundingBaseUrl': groundingBaseUrl,
    'idleDisconnectSec': idleDisconnectSec,
    'framePolicy': framePolicy,
    'maxContinuousMinutes': maxContinuousMinutes,
    'confirmHighRisk': confirmHighRisk,
    'dashscopeKeyConfigured': dashscopeKeyConfigured,
    'volcRealtimeConfigured': volcRealtimeConfigured,
    'groundingKeyConfigured': groundingKeyConfigured,
    'lastVerifiedAt': lastVerifiedAt,
  };
}

class SkydiveReadiness {
  const SkydiveReadiness({
    required this.ok,
    required this.ready,
    required this.missing,
    required this.agent,
    required this.config,
    required this.reusableCredentials,
    required this.usage,
  });

  final bool ok;
  final bool ready;
  final List<String> missing;
  final Map<String, dynamic> agent;
  final SkydiveConfig config;
  final List<Map<String, dynamic>> reusableCredentials;
  final Map<String, dynamic> usage;

  factory SkydiveReadiness.fromJson(dynamic raw) {
    final map = raw is Map ? raw : const <String, dynamic>{};
    return SkydiveReadiness(
      ok: map['ok'] == true,
      ready: map['ready'] == true,
      missing: (map['missing'] is List)
          ? (map['missing'] as List).map((e) => e.toString()).toList()
          : const <String>[],
      agent: map['agent'] is Map
          ? Map<String, dynamic>.from(map['agent'] as Map)
          : const <String, dynamic>{},
      config: SkydiveConfig.fromJson(map['config']),
      reusableCredentials: map['reusableCredentials'] is List
          ? (map['reusableCredentials'] as List)
                .whereType<Map>()
                .map((e) => Map<String, dynamic>.from(e))
                .toList()
          : const <Map<String, dynamic>>[],
      usage: map['usage'] is Map
          ? Map<String, dynamic>.from(map['usage'] as Map)
          : const <String, dynamic>{},
    );
  }
}

class SkydiveProbeResult {
  const SkydiveProbeResult({
    required this.ok,
    required this.provider,
    required this.model,
    required this.latencyMs,
    required this.errorCode,
    required this.message,
  });

  final bool ok;
  final String provider;
  final String model;
  final int? latencyMs;
  final String errorCode;
  final String message;

  factory SkydiveProbeResult.fromJson(dynamic raw) {
    final map = raw is Map ? raw : const <String, dynamic>{};
    return SkydiveProbeResult(
      ok: map['ok'] == true,
      provider: map['provider']?.toString() ?? '',
      model: map['model']?.toString() ?? '',
      latencyMs: (map['latencyMs'] as num?)?.toInt(),
      errorCode: map['errorCode']?.toString() ?? '',
      message: map['message']?.toString() ?? '',
    );
  }
}

class SkydiveService extends ChangeNotifier {
  SkydiveService({
    required this.settings,
    http.Client? httpClient,
    WsTicketClient? wsTicketClient,
    WebSocketChannel Function(Uri)? channelFactory,
    AudioRecorder? recorder,
  }) : _http = httpClient ?? http.Client(),
       _ownsHttp = httpClient == null,
       _auth = WsTicketConnectionGate(wsTicketClient ?? WsTicketClient()),
       _connect = channelFactory ?? WebSocketChannel.connect,
       _recorder = recorder ?? AudioRecorder();

  final SettingsService settings;
  final http.Client _http;
  final bool _ownsHttp;
  final WsTicketConnectionGate _auth;
  final WebSocketChannel Function(Uri) _connect;
  final AudioRecorder _recorder;
  final SkydivePreRollBuffer preRoll = SkydivePreRollBuffer();
  final SkydiveGenerationFilter generationFilter = SkydiveGenerationFilter();

  SkydiveSessionState _state = SkydiveSessionState.standby;
  SkydiveSessionState get state => _state;
  String? micOwner;
  String? errorMessage;
  String userTranscript = '';
  String assistantTranscript = '';
  double level = 0;
  bool muted = false;
  bool remoteViewing = true;
  int activeGenId = 0;
  String? confirmId;
  String? confirmLabel;
  DateTime? confirmExpiresAt;
  SkydiveReadiness? readinessData;
  SkydiveConfig config = const SkydiveConfig();
  SkydiveProbeResult? lastProbe;

  void Function(Uint8List pcm, int genId)? onAudioFrame;
  void Function(Map<String, dynamic> message)? onMessage;

  WebSocketChannel? _channel;
  StreamSubscription<dynamic>? _socketSub;
  StreamSubscription<Uint8List>? _micSub;
  bool _capturing = false;
  bool _closed = false;
  int _speechMs = 0;
  int _seq = 0;
  bool _aiSpeaking = false;
  AudioPlayer? _audioPlayer;
  StreamController<List<int>>? _audioController;

  Map<String, String> get _headers => {
    'Content-Type': 'application/json',
    if (settings.token.isNotEmpty) 'X-Access-Token': settings.token,
  };

  Future<SkydiveReadiness> fetchReadiness() async {
    final response = await _http.get(
      Uri.parse(settings.buildHttpUrl('/api/skydive/readiness')),
      headers: _headers,
    );
    final data = _decode(response);
    readinessData = SkydiveReadiness.fromJson(data);
    config = readinessData!.config;
    notifyListeners();
    return readinessData!;
  }

  Future<SkydiveConfig> fetchConfig() async {
    final response = await _http.get(
      Uri.parse(settings.buildHttpUrl('/api/skydive/config')),
      headers: _headers,
    );
    config = SkydiveConfig.fromJson(_decode(response));
    notifyListeners();
    return config;
  }

  Future<SkydiveConfig> updateConfig(
    Map<String, dynamic> values, {
    Map<String, dynamic>? secrets,
    String? reuseCredentialId,
  }) async {
    final body = <String, dynamic>{...values};
    if (secrets != null && secrets.isNotEmpty) body['secrets'] = secrets;
    if (reuseCredentialId != null && reuseCredentialId.isNotEmpty) {
      body['reuseCredentialId'] = reuseCredentialId;
    }
    final response = await _http.put(
      Uri.parse(settings.buildHttpUrl('/api/skydive/config')),
      headers: _headers,
      body: jsonEncode(body),
    );
    config = SkydiveConfig.fromJson(_decode(response));
    notifyListeners();
    return config;
  }

  Future<SkydiveProbeResult> probe({
    String? provider,
    String? model,
    Map<String, dynamic>? secrets,
    String? reuseCredentialId,
  }) async {
    final response = await _http.post(
      Uri.parse(settings.buildHttpUrl('/api/skydive/probe')),
      headers: _headers,
      body: jsonEncode({
        if (provider != null) 'provider': provider,
        if (model != null) 'model': model,
        if (secrets != null && secrets.isNotEmpty) 'secrets': secrets,
        if (reuseCredentialId != null && reuseCredentialId.isNotEmpty)
          'reuseCredentialId': reuseCredentialId,
      }),
    );
    lastProbe = SkydiveProbeResult.fromJson(_decode(response));
    notifyListeners();
    return lastProbe!;
  }

  Future<void> connect({int? viewedPtsUs}) async {
    if (_channel != null) return;
    _closed = false;
    _state = SkydiveSessionState.connecting;
    errorMessage = null;
    notifyListeners();
    try {
      final socket = buildMulticcWebSocketUri(
        host: settings.host,
        path: MulticcWsPath.skydive,
      );
      final ticketEndpoint = Uri.parse(
        settings.buildHttpUrl('/api/auth/ws-ticket'),
      );
      final attempt = _auth.begin(
        socketUri: socket,
        ticketEndpoint: ticketEndpoint,
        accessToken: settings.token,
      );
      final authorized = await attempt.authorizedUri;
      if (!attempt.isCurrent || _closed) return;
      _channel = _connect(authorized);
      _socketSub = _channel!.stream.listen(
        _onSocketData,
        onError: (Object e) => _fail(e.toString()),
        onDone: () => _fail('连接已关闭'),
        cancelOnError: true,
      );
      _sendJson({
        't': 'mic.acquire',
        'deviceId': 'flutter-${DateTime.now().millisecondsSinceEpoch}',
        'clientKind': 'flutter',
        'remoteViewing': remoteViewing,
        if (viewedPtsUs != null) 'viewedPtsUs': viewedPtsUs,
      });
      await _startCapture();
    } catch (e) {
      _fail(e.toString());
    }
  }

  Future<void> disconnect() async {
    _closed = true;
    _auth.invalidate();
    await _stopCapture();
    await _stopAudioPlayback();
    await _socketSub?.cancel();
    _socketSub = null;
    await _channel?.sink.close();
    _channel = null;
    _state = SkydiveSessionState.standby;
    _aiSpeaking = false;
    notifyListeners();
  }

  void sendText(String text, {int? viewedPtsUs}) {
    final value = text.trim();
    if (value.isEmpty) return;
    _sendJson({
      't': 'text.input',
      'text': value,
      if (viewedPtsUs != null) 'viewedPtsUs': viewedPtsUs,
    });
  }

  void confirmAction() {
    if (confirmId == null) return;
    final id = confirmId;
    confirmId = null;
    confirmLabel = null;
    confirmExpiresAt = null;
    _sendJson({'t': 'action.confirm', 'confirmId': id});
    notifyListeners();
  }

  void abortAction() {
    if (confirmId == null) return;
    final id = confirmId;
    confirmId = null;
    confirmLabel = null;
    confirmExpiresAt = null;
    _sendJson({'t': 'action.abort', 'confirmId': id});
    notifyListeners();
  }

  void syncPts(int ptsUs) =>
      _sendJson({'t': 'pts.heartbeat', 'viewedPtsUs': ptsUs});

  Future<void> _startCapture() async {
    if (_capturing) return;
    if (!await _recorder.hasPermission()) {
      throw StateError('麦克风权限未授予');
    }
    final session = await AudioSession.instance;
    await session.configure(
      AudioSessionConfiguration(
        avAudioSessionCategory: AVAudioSessionCategory.playAndRecord,
        avAudioSessionCategoryOptions:
            AVAudioSessionCategoryOptions.allowBluetooth |
            AVAudioSessionCategoryOptions.defaultToSpeaker,
        avAudioSessionMode: AVAudioSessionMode.voiceChat,
        androidAudioAttributes: const AndroidAudioAttributes(
          contentType: AndroidAudioContentType.speech,
          usage: AndroidAudioUsage.voiceCommunication,
        ),
        androidAudioFocusGainType: AndroidAudioFocusGainType.gainTransient,
      ),
    );
    await session.setActive(true);
    final stream = await _recorder.startStream(
      const RecordConfig(
        encoder: AudioEncoder.pcm16bits,
        numChannels: 1,
        sampleRate: 16000,
        autoGain: true,
        echoCancel: true,
        noiseSuppress: true,
      ),
    );
    _capturing = true;
    _micSub = stream.listen(_onMicChunk);
  }

  Future<void> _stopCapture() async {
    await _micSub?.cancel();
    _micSub = null;
    _capturing = false;
    try {
      await _recorder.stop();
    } catch (_) {}
  }

  void _onMicChunk(Uint8List chunk) {
    if (!_capturing || chunk.isEmpty) return;
    final rms = _rms(chunk);
    level = level * .6 + rms * .4;
    preRoll.add(chunk);
    final speech = rms > .022;
    if (speech) {
      _speechMs += math.max(20, chunk.length ~/ 32);
    } else {
      _speechMs = 0;
    }
    if (_state == SkydiveSessionState.standby) {
      if (_speechMs >= 120) _wake();
    } else if (_state == SkydiveSessionState.active) {
      if (_aiSpeaking && _speechMs >= 120) _bargeIn();
      _sendPcm(chunk);
    }
    notifyListeners();
  }

  void _wake() {
    _sendJson({'t': 'wake'});
    _sendJson({'t': 'speech.anchor'});
    final pcm = preRoll.drain(maxBytes: 16000);
    for (var offset = 0, seq = 0; offset < pcm.length; offset += 640, seq++) {
      final end = math.min(offset + 640, pcm.length);
      _sendPcm(Uint8List.sublistView(pcm, offset, end));
    }
    _state = SkydiveSessionState.active;
    notifyListeners();
  }

  void _sendPcm(Uint8List pcm) {
    if (muted || _channel == null) return;
    _channel!.sink.add(
      SkydiveBinaryFrame.encode(kind: 1, codec: 1, seq: _seq++, pcm: pcm),
    );
  }

  void _bargeIn() {
    if (!_aiSpeaking) return;
    generationFilter.cut(activeGenId);
    _aiSpeaking = false;
    _sendJson({'t': 'barge_in', 'cutGenId': activeGenId});
    unawaited(_stopAudioPlayback());
    onAudioFrame?.call(Uint8List(0), activeGenId);
  }

  void _onSocketData(dynamic raw) {
    if (raw is List<int>) {
      final frame = SkydiveBinaryFrame.decode(Uint8List.fromList(raw));
      if (frame == null || frame.kind != 2 || frame.codec != 2) return;
      if (!generationFilter.accepts(frame.genId)) return;
      _audioController?.add(frame.pcm);
      onAudioFrame?.call(frame.pcm, frame.genId);
      return;
    }
    if (raw is! String) return;
    final decoded = jsonDecode(raw);
    if (decoded is! Map) return;
    final message = Map<String, dynamic>.from(decoded);
    onMessage?.call(message);
    final type = message['t']?.toString();
    switch (type) {
      case 'session.state':
        final state = message['state']?.toString();
        _state = state == 'active'
            ? SkydiveSessionState.active
            : state == 'error'
            ? SkydiveSessionState.error
            : SkydiveSessionState.standby;
        micOwner = message['micOwner']?.toString();
        activeGenId = (message['ttsGenId'] as num?)?.toInt() ?? activeGenId;
        errorMessage = message['message']?.toString();
      case 'reply.start':
        activeGenId = (message['genId'] as num?)?.toInt() ?? activeGenId;
        generationFilter.reset();
        _aiSpeaking = true;
        unawaited(_startAudioPlayback());
      case 'reply.done':
        _aiSpeaking = false;
        unawaited(_stopAudioPlayback());
      case 'transcript.user':
        userTranscript = message['text']?.toString() ?? '';
      case 'transcript.assistant':
        assistantTranscript = message['text']?.toString() ?? '';
      case 'action.confirm_required':
        confirmId = message['confirmId']?.toString();
        confirmLabel = message['label']?.toString();
        final expires = (message['expiresMs'] as num?)?.toInt();
        confirmExpiresAt = expires == null
            ? null
            : DateTime.now().add(Duration(milliseconds: expires));
      case 'action.result':
        confirmId = null;
        confirmLabel = null;
        confirmExpiresAt = null;
        final summary = message['summary']?.toString() ?? '';
        if (summary.isNotEmpty) {
          assistantTranscript = summary;
        }
      case 'mic.revoked':
        micOwner = message['by']?.toString();
        _state = SkydiveSessionState.standby;
      case 'control.yielded':
        micOwner = message['by']?.toString();
    }
    notifyListeners();
  }

  void _sendJson(Map<String, dynamic> message) {
    if (_channel == null) return;
    _channel!.sink.add(jsonEncode(message));
  }

  double _rms(Uint8List bytes) {
    var sum = 0.0;
    var count = 0;
    for (var i = 0; i + 1 < bytes.length; i += 2) {
      var sample = bytes[i] | (bytes[i + 1] << 8);
      if (sample >= 0x8000) sample -= 0x10000;
      sum += sample * sample;
      count++;
    }
    return count == 0 ? 0 : math.sqrt(sum / count) / 32768;
  }

  dynamic _decode(http.Response response) {
    if (response.statusCode < 200 || response.statusCode >= 300) {
      throw StateError('Skydive HTTP ${response.statusCode}');
    }
    return jsonDecode(response.body);
  }

  void _fail(String message) {
    if (_closed) return;
    errorMessage = message;
    _state = SkydiveSessionState.error;
    unawaited(_stopCapture());
    unawaited(_stopAudioPlayback());
    notifyListeners();
  }

  Future<void> _startAudioPlayback() async {
    await _stopAudioPlayback();
    final controller = StreamController<List<int>>();
    final player = AudioPlayer();
    _audioController = controller;
    _audioPlayer = player;
    try {
      await player.setAudioSource(_SkydivePcmSource(controller.stream));
      await player.play();
    } catch (_) {
      await _stopAudioPlayback();
    }
  }

  Future<void> _stopAudioPlayback() async {
    final controller = _audioController;
    final player = _audioPlayer;
    _audioController = null;
    _audioPlayer = null;
    await controller?.close();
    await player?.stop();
    await player?.dispose();
  }

  @override
  void dispose() {
    _closed = true;
    _auth.invalidate();
    unawaited(_socketSub?.cancel());
    unawaited(_stopCapture());
    unawaited(_stopAudioPlayback());
    unawaited(_channel?.sink.close());
    if (_ownsHttp) _http.close();
    super.dispose();
  }
}

class _SkydivePcmSource extends StreamAudioSource {
  _SkydivePcmSource(this._pcm) : super(tag: 'skydive-pcm');

  final Stream<List<int>> _pcm;

  @override
  Future<StreamAudioResponse> request([int? start, int? end]) async {
    return StreamAudioResponse(
      rangeRequestsSupported: false,
      sourceLength: null,
      contentLength: null,
      offset: 0,
      contentType: 'audio/wav',
      stream: Stream<List<int>>.multi((multi) async {
        multi.add(_wavHeader());
        await for (final chunk in _pcm) {
          multi.add(chunk);
        }
        await multi.close();
      }),
    );
  }

  Uint8List _wavHeader() {
    final header = Uint8List(44);
    final data = ByteData.sublistView(header);
    void ascii(int offset, String value) {
      for (var i = 0; i < value.length; i++) {
        header[offset + i] = value.codeUnitAt(i);
      }
    }

    ascii(0, 'RIFF');
    data.setUint32(4, 0xffffffff, Endian.little);
    ascii(8, 'WAVE');
    ascii(12, 'fmt ');
    data.setUint32(16, 16, Endian.little);
    data.setUint16(20, 1, Endian.little);
    data.setUint16(22, 1, Endian.little);
    data.setUint32(24, 24000, Endian.little);
    data.setUint32(28, 48000, Endian.little);
    data.setUint16(32, 2, Endian.little);
    data.setUint16(34, 16, Endian.little);
    ascii(36, 'data');
    data.setUint32(40, 0xffffffff, Endian.little);
    return header;
  }
}
