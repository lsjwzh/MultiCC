import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:http/http.dart' as http;
import 'package:http_parser/http_parser.dart';
import 'package:path_provider/path_provider.dart';
import 'package:record/record.dart';

import 'settings_service.dart';

/// 一次性的「录一段 → 整段转写」：`/api/voice/stt`。
///
/// All input-bar dictation uses this path. Realtime voice calls have a separate
/// service and are not part of this recorder.
///
/// 这份契约只把上面那几个动作列出来，好让语音输入那份共用交互在测试里能塞一个
/// 假录音器进来（真录音要平台通道，widget 测试里没有）。
abstract class VoiceClipRecording {
  bool get isRecording;
  bool get isTranscribing;

  Future<bool> start();
  Future<String> stopAndTranscribe(SettingsService settings);
  Future<void> cancel();
  void dispose();
}

class VoiceClipRecorder implements VoiceClipRecording {
  VoiceClipRecorder({AudioRecorder? recorder})
    : _recorder = recorder ?? AudioRecorder();

  final AudioRecorder _recorder;

  bool _recording = false;
  bool _transcribing = false;

  @override
  bool get isRecording => _recording;

  @override
  bool get isTranscribing => _transcribing;

  bool get isBusy => _recording || _transcribing;

  /// 开录。拿不到麦克风权限就返回 false（Web 那边是 `getUserMedia` 抛异常，
  /// 文案「无法访问麦克风，请检查浏览器权限。」）。
  @override
  Future<bool> start() async {
    if (_recording) return true;
    if (!await _recorder.hasPermission()) return false;
    final dir = await getTemporaryDirectory();
    // Codex's official `/backend-api/transcribe` endpoint accepts the same
    // PCM16 WAV payload produced by the CLI reliably. AAC-in-an-M4A container
    // recordings intermittently reach the endpoint as an opaque ASR 500, so
    // keep the one-shot clip in the lossless format used by local SenseVoice
    // and the official relay.
    final path =
        '${dir.path}/multicc_voice_${DateTime.now().millisecondsSinceEpoch}.wav';
    await _recorder.start(
      const RecordConfig(
        encoder: AudioEncoder.wav,
        numChannels: 1,
        sampleRate: 16000,
      ),
      path: path,
    );
    _recording = true;
    return true;
  }

  /// 停下来并转写，返回识别到的文本（可能是空串 —— 服务端没听清）。
  ///
  /// 转写失败抛 [VoiceClipException]；录音本身出问题（没在录、文件没了）返回
  /// 空串，跟「什么都没识别到」一个下场。
  @override
  Future<String> stopAndTranscribe(SettingsService settings) async {
    if (!_recording) return '';
    final path = await _recorder.stop();
    _recording = false;
    if (path == null) return '';

    _transcribing = true;
    try {
      final uri = Uri.parse(settings.buildHttpUrl('/api/voice/stt'));
      final req = http.MultipartRequest('POST', uri);
      if (settings.token.isNotEmpty) {
        req.headers['X-Access-Token'] = settings.token;
      }
      req.files.add(
        await http.MultipartFile.fromPath(
          'file',
          path,
          contentType: MediaType('audio', 'wav'),
        ),
      );
      final res = await req.send().timeout(const Duration(seconds: 60));
      final body = await res.stream.bytesToString();
      Map<String, dynamic>? json;
      try {
        final decoded = jsonDecode(body);
        if (decoded is Map<String, dynamic>) json = decoded;
      } catch (_) {
        // Keep the HTTP status as the useful error when a proxy returned HTML.
      }
      if (res.statusCode != 200) {
        throw VoiceClipException(
          statusCode: res.statusCode,
          code: json?['code']?.toString(),
          message: (json?['error'] ?? json?['message'])?.toString(),
          body: body,
        );
      }
      if (json == null) {
        throw VoiceClipException(
          statusCode: res.statusCode,
          message: 'invalid response',
          body: body,
        );
      }
      final text = (json['text'] as String? ?? '').trim();
      // 转写成功之后录音就没用了 —— 留着只会在临时目录里越堆越多。
      unawaited(_deleteQuietly(path));
      return text;
    } on VoiceClipException {
      rethrow;
    } catch (e) {
      throw VoiceClipException(cause: e);
    } finally {
      _transcribing = false;
    }
  }

  /// 丢掉这一段（用户中途取消，或者宿主不想要了）。
  @override
  Future<void> cancel() async {
    if (!_recording) return;
    final path = await _recorder.stop();
    _recording = false;
    if (path != null) await _deleteQuietly(path);
  }

  @override
  void dispose() {
    _recorder.dispose();
  }

  static Future<void> _deleteQuietly(String path) async {
    try {
      final file = File(path);
      if (file.existsSync()) await file.delete();
    } catch (_) {
      // 临时目录里的一个文件而已，删不掉不该影响转写结果。
    }
  }
}

/// 转写失败的两副面孔：服务端回了非 200，或者路上出了别的事。
///
/// `toString` 拼出来的就是原来聊天页 SnackBar 上那两句
/// （`STT failed: 500` / `STT error: …`），所以搬过来之后提示不变。
class VoiceClipException implements Exception {
  const VoiceClipException({
    this.statusCode,
    this.code,
    this.message,
    this.body,
    this.cause,
  });

  final int? statusCode;
  final String? code;
  final String? message;
  final String? body;
  final Object? cause;

  @override
  String toString() {
    final detail = message?.trim();
    final suffix = detail == null || detail.isEmpty ? '' : ': $detail';
    if (statusCode != null) {
      final machineCode = code == null || code!.isEmpty ? '' : ' [$code]';
      return 'STT failed: $statusCode$machineCode$suffix';
    }
    return 'STT error: ${cause ?? detail ?? body ?? 'unknown error'}';
  }
}
