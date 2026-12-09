import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:stream_channel/stream_channel.dart';
import 'package:web_socket_channel/web_socket_channel.dart';

import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/services/voice_dictation_service.dart';
import 'package:multicc_app/services/ws_ticket_service.dart';

class _FakeSink implements WebSocketSink {
  _FakeSink(this.sent, {this.onAdd, this.onClose});

  final List<dynamic> sent;
  final void Function(dynamic data)? onAdd;
  final void Function()? onClose;
  bool throwOnAdd = false;
  bool closed = false;

  @override
  void add(dynamic data) {
    if (throwOnAdd) {
      throw StateError('socket closed');
    }
    sent.add(data);
    onAdd?.call(data);
  }

  @override
  void addError(Object error, [StackTrace? stackTrace]) {}

  @override
  Future<void> addStream(Stream stream) => Future.value();

  @override
  Future<void> close([int? closeCode, String? closeReason]) async {
    closed = true;
    onClose?.call();
  }

  @override
  Future<void> get done => Future.value();
}

class _FakeChannel extends StreamChannelMixin<dynamic>
    implements WebSocketChannel {
  _FakeChannel({void Function(dynamic data)? onClientSend})
    : incoming = StreamController<dynamic>.broadcast(),
      sent = <dynamic>[] {
    fakeSink = _FakeSink(
      sent,
      onAdd: onClientSend,
      onClose: () {
        if (!incoming.isClosed) {
          incoming.close();
        }
      },
    );
  }

  final StreamController<dynamic> incoming;
  final List<dynamic> sent;
  late final _FakeSink fakeSink;

  void sendJson(Map<String, dynamic> msg) {
    if (!incoming.isClosed) {
      incoming.add(jsonEncode(msg));
    }
  }

  void dropFromServer({bool withError = false}) {
    if (!incoming.isClosed) {
      if (withError) {
        incoming.addError(StateError('reset by peer'));
      }
      incoming.close();
    }
  }

  List<Map<String, dynamic>> get sentControlMessages => sent
      .whereType<String>()
      .map((s) => Map<String, dynamic>.from(jsonDecode(s) as Map))
      .toList();

  List<Uint8List> get sentAudioChunks => sent.whereType<Uint8List>().toList();

  @override
  String? get protocol => null;

  @override
  int? get closeCode => null;

  @override
  String? get closeReason => null;

  @override
  Future<void> get ready => Future.value();

  @override
  WebSocketSink get sink => fakeSink;

  @override
  Stream<dynamic> get stream => incoming.stream;
}

class _FakeMicHarness {
  int openCount = 0;
  int closeCount = 0;
  final List<int> requestedRates = <int>[];
  StreamController<Uint8List>? _controller;

  Future<VoiceMic?> open(int sampleRate) async {
    openCount++;
    requestedRates.add(sampleRate);
    final ctrl = StreamController<Uint8List>.broadcast();
    _controller = ctrl;
    return VoiceMic(
      frames: ctrl.stream,
      close: () async {
        closeCount++;
        if (!ctrl.isClosed) {
          await ctrl.close();
        }
      },
    );
  }

  void emitPcm(Uint8List chunk) {
    _controller?.add(chunk);
  }
}

Uint8List _pcmFromSamples(List<int> samples) {
  final out = Uint8List(samples.length * 2);
  final bd = ByteData.sublistView(out);
  for (var i = 0; i < samples.length; i++) {
    bd.setInt16(i * 2, samples[i].clamp(-32768, 32767), Endian.little);
  }
  return out;
}

List<int> _samplesFromPcm(Uint8List bytes) {
  final count = bytes.length ~/ 2;
  final bd = ByteData.sublistView(bytes);
  return List<int>.generate(count, (i) => bd.getInt16(i * 2, Endian.little));
}

Future<SettingsService> _setupSettings({
  String host = 'https://example.test',
  String token = 'tok-1',
}) async {
  SharedPreferences.setMockInitialValues({});
  final settings = await SettingsService.getInstance();
  await settings.save(host: host, token: token);
  return settings;
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  group('resamplePcm16Le', () {
    test('returns identical buffer when sample rates match', () {
      final input = _pcmFromSamples([0, 1000, -2000, 32767]);
      final out = resamplePcm16Le(input, 16000, 16000);
      expect(identical(out, input), isTrue);
    });

    test('upsamples 16kHz to 24kHz with linear interpolation', () {
      // Constant DC signal stays exact.
      final dc = _pcmFromSamples(List<int>.filled(320, 4096));
      final dcUp = resamplePcm16Le(dc, 16000, 24000);
      expect(dcUp.length, 480 * 2);
      expect(_samplesFromPcm(dcUp), everyElement(4096));

      // Linear ramp [0, 300, 600, 900] -> 6 samples at 24kHz (step 2/3 sample).
      final ramp = _pcmFromSamples([0, 300, 600, 900]);
      final rampUp = resamplePcm16Le(ramp, 16000, 24000);
      final samples = _samplesFromPcm(rampUp);
      expect(samples.length, 6);
      expect(samples[0], 0);
      expect(samples[1], 200);
      expect(samples[2], 400);
      expect(samples[3], 600);
      expect(samples[4], 800);
      expect(samples[5], 900);
    });

    test('downsamples 16kHz to 8kHz and respects sublistView offsets', () {
      final raw = _pcmFromSamples([111, 222, 100, 200, 300, 400]);
      final view = Uint8List.sublistView(raw, 4); // [100, 200, 300, 400]
      final down = resamplePcm16Le(view, 16000, 8000);
      expect(_samplesFromPcm(down), [100, 300]);
    });

    test('handles empty / short / invalid inputs safely', () {
      expect(resamplePcm16Le(Uint8List(0), 16000, 24000), isEmpty);
      expect(resamplePcm16Le(Uint8List(1), 16000, 24000).length, 1);
      final input = _pcmFromSamples([10, 20]);
      expect(resamplePcm16Le(input, 0, 24000), same(input));
    });
  });

  group('VoiceDictationService parallel mic + pre-buffer', () {
    test(
      'transitions to listening as soon as mic opens and flushes pre-buffer on ready',
      () async {
        final settings = await _setupSettings();
        final ticketGate = Completer<http.Response>();
        final mic = _FakeMicHarness();
        final channels = <_FakeChannel>[];

        final service = VoiceDictationService(
          settings: settings,
          httpClient: MockClient((req) {
            if (req.url.path == '/api/auth/ws-ticket') {
              return ticketGate.future;
            }
            return Future.value(http.Response('{}', 200));
          }),
          channelFactory: (_) {
            final ch = _FakeChannel();
            channels.add(ch);
            return ch;
          },
          micOpener: mic.open,
        );
        addTearDown(service.dispose);

        final startFuture = service.start();
        // Let microtasks run so mic opens while ws-ticket is still blocked.
        await Future<void>.delayed(Duration.zero);
        expect(mic.openCount, 1);
        expect(mic.requestedRates, [16000]);
        expect(service.state, VoiceDictationState.listening);
        expect(channels, isEmpty);

        // Emit PCM chunks BEFORE WS even connects.
        final c1 = _pcmFromSamples([10, 20, 30, 40]);
        final c2 = _pcmFromSamples([50, 60, 70, 80]);
        mic.emitPcm(c1);
        mic.emitPcm(c2);

        // Release ws-ticket so WS connects and sends {"type":"start"}.
        ticketGate.complete(
          http.Response('{"ticket":"t1","path":"/ws/voice"}', 200),
        );
        expect(await startFuture, isTrue);
        expect(channels.length, 1);
        expect(channels.first.sentControlMessages.first['type'], 'start');
        // Still waiting for ready -> audio still buffered, not yet sent.
        expect(channels.first.sentAudioChunks, isEmpty);

        // Server sends ready -> pre-buffered chunks flush in order.
        channels.first.sendJson({'type': 'ready', 'sampleRate': 16000});
        await Future<void>.delayed(Duration.zero);
        expect(channels.first.sentAudioChunks, [c1, c2]);

        // Live chunks go straight through.
        final c3 = _pcmFromSamples([90, 100]);
        mic.emitPcm(c3);
        await Future<void>.delayed(Duration.zero);
        expect(channels.first.sentAudioChunks, [c1, c2, c3]);
      },
    );

    test('caps pre-buffer at maxPreBufferBytes (5s) keeping newest audio', () async {
      final settings = await _setupSettings();
      final mic = _FakeMicHarness();
      final channels = <_FakeChannel>[];

      final service = VoiceDictationService(
        settings: settings,
        httpClient: MockClient(
          (_) async => http.Response('{"ticket":"t1","path":"/ws/voice"}', 200),
        ),
        channelFactory: (_) {
          final ch = _FakeChannel();
          channels.add(ch);
          return ch;
        },
        micOpener: mic.open,
      );
      addTearDown(service.dispose);

      expect(await service.start(), isTrue);

      // Push 3 chunks of 80,000 bytes each (total 240,000 > 160,000 cap).
      final oldChunk = Uint8List(80000)..fillRange(0, 80000, 1);
      final midChunk = Uint8List(80000)..fillRange(0, 80000, 2);
      final newChunk = Uint8List(80000)..fillRange(0, 80000, 3);
      mic.emitPcm(oldChunk);
      mic.emitPcm(midChunk);
      mic.emitPcm(newChunk);
      await Future<void>.delayed(Duration.zero);

      channels.first.sendJson({'type': 'ready', 'sampleRate': 16000});
      await Future<void>.delayed(Duration.zero);

      final flushed = channels.first.sentAudioChunks;
      final totalBytes = flushed.fold<int>(0, (sum, c) => sum + c.length);
      expect(totalBytes, lessThanOrEqualTo(VoiceDictationService.maxPreBufferBytes));
      expect(totalBytes, 160000);
      expect(flushed.first[0], 2);
      expect(flushed.last[0], 3);
    });

    test(
      'resamples pre-buffered and live PCM16 when server ready requests 24kHz without reopening mic',
      () async {
        final settings = await _setupSettings();
        final mic = _FakeMicHarness();
        final channels = <_FakeChannel>[];

        final service = VoiceDictationService(
          settings: settings,
          httpClient: MockClient(
            (_) async =>
                http.Response('{"ticket":"t1","path":"/ws/voice"}', 200),
          ),
          channelFactory: (_) {
            final ch = _FakeChannel();
            channels.add(ch);
            return ch;
          },
          micOpener: mic.open,
        );
        addTearDown(service.dispose);

        expect(await service.start(), isTrue);
        final pre = _pcmFromSamples(List<int>.filled(320, 1234));
        mic.emitPcm(pre);
        await Future<void>.delayed(Duration.zero);
        expect(channels.first.sentAudioChunks, isEmpty);

        channels.first.sendJson({'type': 'ready', 'sampleRate': 24000});
        await Future<void>.delayed(Duration.zero);

        final live = _pcmFromSamples(List<int>.filled(160, -567));
        mic.emitPcm(live);
        await Future<void>.delayed(Duration.zero);

        expect(mic.openCount, 1);
        expect(channels.first.sentAudioChunks.length, 2);
        expect(channels.first.sentAudioChunks[0].length, 480 * 2);
        expect(
          _samplesFromPcm(channels.first.sentAudioChunks[0]),
          everyElement(1234),
        );
        expect(channels.first.sentAudioChunks[1].length, 240 * 2);
        expect(
          _samplesFromPcm(channels.first.sentAudioChunks[1]),
          everyElement(-567),
        );
      },
    );

    test(
      'commit() before ready waits for ready, flushes pre-buffer before stop, and returns transcript',
      () async {
        final settings = await _setupSettings();
        final mic = _FakeMicHarness();
        final channels = <_FakeChannel>[];

        final service = VoiceDictationService(
          settings: settings,
          readyGrace: const Duration(seconds: 2),
          finalGrace: const Duration(milliseconds: 500),
          pollInterval: const Duration(milliseconds: 10),
          httpClient: MockClient(
            (_) async =>
                http.Response('{"ticket":"t1","path":"/ws/voice"}', 200),
          ),
          channelFactory: (_) {
            late final _FakeChannel ch;
            ch = _FakeChannel(
              onClientSend: (data) {
                if (data is String && jsonDecode(data)['type'] == 'stop') {
                  Future<void>.microtask(
                    () => ch.sendJson({'type': 'done', 'text': '你好'}),
                  );
                }
              },
            );
            channels.add(ch);
            return ch;
          },
          micOpener: mic.open,
        );
        addTearDown(service.dispose);

        expect(await service.start(), isTrue);
        final pre = _pcmFromSamples([100, 200, 300, 400]);
        mic.emitPcm(pre);
        await Future<void>.delayed(Duration.zero);

        // User commits BEFORE ready arrives.
        final commitFuture = service.commit();
        await Future<void>.delayed(const Duration(milliseconds: 20));
        expect(service.state, VoiceDictationState.finalizing);
        expect(mic.closeCount, 1);
        // stop must not have been sent before ready.
        expect(
          channels.first.sentControlMessages.where((m) => m['type'] == 'stop'),
          isEmpty,
        );

        // Now server replies ready -> pre-buffer flushes, then stop is sent, then done arrives.
        channels.first.sendJson({'type': 'ready', 'sampleRate': 16000});
        final result = await commitFuture;
        expect(result.text, '你好');
        expect(service.state, VoiceDictationState.done);

        // Verify strict wire ordering: start -> binary PCM -> stop.
        final sent = channels.first.sent;
        final audioIdx = sent.indexWhere((e) => e is Uint8List);
        final stopIdx = sent.indexWhere(
          (e) => e is String && jsonDecode(e)['type'] == 'stop',
        );
        expect(audioIdx, greaterThan(0));
        expect(stopIdx, greaterThan(audioIdx));
      },
    );

    test(
      'cleans up already-opened mic when WS fails with voice_not_ready or connect error',
      () async {
        final settings = await _setupSettings();

        // Case A: ticket error after mic opened.
        final micA = _FakeMicHarness();
        final ticketGate = Completer<http.Response>();
        final svcA = VoiceDictationService(
          settings: settings,
          httpClient: MockClient((_) => ticketGate.future),
          channelFactory: (_) => _FakeChannel(),
          micOpener: micA.open,
        );
        addTearDown(svcA.dispose);

        final startA = svcA.start();
        await Future<void>.delayed(Duration.zero);
        expect(micA.openCount, 1);
        expect(svcA.state, VoiceDictationState.listening);

        ticketGate.complete(http.Response('forbidden', 403));
        expect(await startA, isFalse);
        expect(svcA.state, VoiceDictationState.failed);
        expect(svcA.error, VoiceDictationError.connect);
        expect(micA.closeCount, 1);

        // Case B: server sends voice_not_ready after mic opened.
        final micB = _FakeMicHarness();
        final channelsB = <_FakeChannel>[];
        final svcB = VoiceDictationService(
          settings: settings,
          httpClient: MockClient(
            (_) async =>
                http.Response('{"ticket":"t1","path":"/ws/voice"}', 200),
          ),
          channelFactory: (_) {
            final ch = _FakeChannel();
            channelsB.add(ch);
            return ch;
          },
          micOpener: micB.open,
        );
        addTearDown(svcB.dispose);

        expect(await svcB.start(), isTrue);
        expect(micB.openCount, 1);
        channelsB.first.sendJson({
          'type': 'error',
          'code': 'voice_not_ready',
          'message': 'ASR not installed',
        });
        await Future<void>.delayed(Duration.zero);
        expect(svcB.state, VoiceDictationState.failed);
        expect(svcB.error, VoiceDictationError.asr);
        expect(svcB.errorCode, 'voice_not_ready');
        expect(micB.closeCount, 1);
      },
    );
  });

  group('VoiceDictationService WS keep-alive reuse & dead-socket recovery', () {
    test(
      'reuses warm WS across turns (skipping ticket + connect), and closes on cancel/host change/idle timeout',
      () async {
        final settings = await _setupSettings();
        var ticketCalls = 0;
        final mic = _FakeMicHarness();
        final channels = <_FakeChannel>[];

        final service = VoiceDictationService(
          settings: settings,
          idleKeepAlive: const Duration(milliseconds: 80),
          finalGrace: const Duration(milliseconds: 500),
          pollInterval: const Duration(milliseconds: 10),
          httpClient: MockClient((req) async {
            if (req.url.path == '/api/auth/ws-ticket') {
              ticketCalls++;
              return http.Response(
                '{"ticket":"t$ticketCalls","path":"/ws/voice"}',
                200,
              );
            }
            return http.Response('{}', 200);
          }),
          channelFactory: (_) {
            late final _FakeChannel ch;
            ch = _FakeChannel(
              onClientSend: (data) {
                if (data is! String) return;
                final msg = jsonDecode(data) as Map;
                if (msg['type'] == 'start') {
                  Future<void>.microtask(
                    () => ch.sendJson({'type': 'ready', 'sampleRate': 16000}),
                  );
                } else if (msg['type'] == 'stop') {
                  Future<void>.microtask(
                    () => ch.sendJson({'type': 'done', 'text': '句子'}),
                  );
                }
              },
            );
            channels.add(ch);
            return ch;
          },
          micOpener: mic.open,
        );
        addTearDown(service.dispose);

        // Turn 1: fetches ticket and opens WS #1.
        expect(await service.start(), isTrue);
        await Future<void>.delayed(Duration.zero);
        final r1 = await service.commit();
        expect(r1.text, '句子');
        expect(ticketCalls, 1);
        expect(channels.length, 1);
        expect(service.hasWarmChannel, isTrue);

        // Turn 2: immediately reuses WS #1 without ticket or new connect!
        expect(await service.start(), isTrue);
        await Future<void>.delayed(Duration.zero);
        final r2 = await service.commit();
        expect(r2.text, '句子');
        expect(ticketCalls, 1);
        expect(channels.length, 1);
        expect(
          channels.first.sentControlMessages
              .where((m) => m['type'] == 'start')
              .length,
          2,
        );

        // Idle timeout closes warm channel automatically.
        await Future<void>.delayed(const Duration(milliseconds: 120));
        expect(service.hasWarmChannel, isFalse);
        expect(channels.first.fakeSink.closed, isTrue);

        // Turn 3 after idle close opens WS #2.
        expect(await service.start(), isTrue);
        await Future<void>.delayed(Duration.zero);
        await service.commit();
        expect(ticketCalls, 2);
        expect(channels.length, 2);
        expect(service.hasWarmChannel, isTrue);

        // Changing host invalidates warm WS #2 -> opens WS #3.
        await settings.save(host: 'https://other.test', token: 'tok-1');
        expect(await service.start(), isTrue);
        await Future<void>.delayed(Duration.zero);
        expect(ticketCalls, 3);
        expect(channels.length, 3);
        expect(channels[1].fakeSink.closed, isTrue);

        // cancel() closes WS #3 immediately.
        service.cancel();
        expect(service.hasWarmChannel, isFalse);
        expect(channels[2].fakeSink.closed, isTrue);
      },
    );

    test(
      'transparently reconnects ONCE when reused socket closes before ready, preserving buffered audio',
      () async {
        final settings = await _setupSettings();
        var ticketCalls = 0;
        final mic = _FakeMicHarness();
        final channels = <_FakeChannel>[];

        final service = VoiceDictationService(
          settings: settings,
          finalGrace: const Duration(milliseconds: 500),
          pollInterval: const Duration(milliseconds: 10),
          httpClient: MockClient((req) async {
            if (req.url.path == '/api/auth/ws-ticket') {
              ticketCalls++;
              return http.Response(
                '{"ticket":"t$ticketCalls","path":"/ws/voice"}',
                200,
              );
            }
            return http.Response('{}', 200);
          }),
          channelFactory: (_) {
            final idx = channels.length;
            late final _FakeChannel ch;
            ch = _FakeChannel(
              onClientSend: (data) {
                if (data is! String) return;
                final msg = jsonDecode(data) as Map;
                if (msg['type'] == 'start') {
                  final startCount = ch.sentControlMessages
                      .where((m) => m['type'] == 'start')
                      .length;
                  if (idx == 0 && startCount == 2) {
                    // Simulate half-open warm socket dying on Turn 2 before ready.
                    Future<void>.microtask(() => ch.dropFromServer());
                  } else {
                    Future<void>.microtask(
                      () => ch.sendJson({'type': 'ready', 'sampleRate': 16000}),
                    );
                  }
                } else if (msg['type'] == 'stop') {
                  Future<void>.microtask(
                    () => ch.sendJson({'type': 'done', 'text': '重连成功'}),
                  );
                }
              },
            );
            channels.add(ch);
            return ch;
          },
          micOpener: mic.open,
        );
        addTearDown(service.dispose);

        // Turn 1 warms up WS #1.
        expect(await service.start(), isTrue);
        await Future<void>.delayed(Duration.zero);
        await service.commit();
        expect(channels.length, 1);
        expect(ticketCalls, 1);

        // Turn 2 reuses WS #1; emit audio immediately while WS #1 dies and auto-reconnects to WS #2.
        expect(await service.start(), isTrue);
        final chunk = _pcmFromSamples([7, 8, 9, 10]);
        mic.emitPcm(chunk);

        // Allow microtasks for WS #1 drop -> fresh ticket -> WS #2 connect -> ready -> flush.
        await Future<void>.delayed(const Duration(milliseconds: 30));

        expect(ticketCalls, 2);
        expect(channels.length, 2);
        expect(service.state, VoiceDictationState.listening);
        expect(channels[1].sentAudioChunks, [chunk]);

        final res = await service.commit();
        expect(res.text, '重连成功');
        expect(service.state, VoiceDictationState.done);
      },
    );

    test(
      'transparently reconnects ONCE when reused socket throws synchronously on send, and fails cleanly if fresh socket also drops',
      () async {
        final settings = await _setupSettings();
        var ticketCalls = 0;
        final mic = _FakeMicHarness();
        final channels = <_FakeChannel>[];

        final service = VoiceDictationService(
          settings: settings,
          httpClient: MockClient((req) async {
            ticketCalls++;
            return http.Response(
              '{"ticket":"t$ticketCalls","path":"/ws/voice"}',
              200,
            );
          }),
          channelFactory: (_) {
            final idx = channels.length;
            late final _FakeChannel ch;
            ch = _FakeChannel(
              onClientSend: (data) {
                if (data is! String) return;
                final msg = jsonDecode(data) as Map;
                if (msg['type'] == 'start') {
                  if (idx == 0) {
                    Future<void>.microtask(
                      () => ch.sendJson({'type': 'ready', 'sampleRate': 16000}),
                    );
                  } else {
                    // Fresh reconnected socket ALSO dies before ready -> must fail without looping.
                    Future<void>.microtask(() => ch.dropFromServer());
                  }
                } else if (msg['type'] == 'stop') {
                  Future<void>.microtask(
                    () => ch.sendJson({'type': 'done', 'text': '一轮'}),
                  );
                }
              },
            );
            channels.add(ch);
            return ch;
          },
          micOpener: mic.open,
        );
        addTearDown(service.dispose);

        // Turn 1 warms WS #1.
        expect(await service.start(), isTrue);
        await Future<void>.delayed(Duration.zero);
        await service.commit();
        expect(channels.length, 1);

        // Make WS #1 throw synchronously on send.
        channels[0].fakeSink.throwOnAdd = true;

        expect(await service.start(), isTrue);
        await Future<void>.delayed(const Duration(milliseconds: 30));

        // Exactly one reconnect attempt, then clean failure + mic closed.
        expect(ticketCalls, 2);
        expect(channels.length, 2);
        expect(service.state, VoiceDictationState.failed);
        expect(service.error, VoiceDictationError.connect);
        expect(mic.closeCount, 2);
      },
    );
    test('WsTicketClient(httpClient:) uses provided reusable client', () async {
      var hits = 0;
      final client = MockClient((req) async {
        hits++;
        expect(req.url.path, '/api/auth/ws-ticket');
        expect(req.headers['X-Access-Token'], 'secret');
        return http.Response('{"ticket":"tk","path":"/ws/voice"}', 200);
      });
      final tickets = WsTicketClient(httpClient: client);
      final uri = await tickets.authorize(
        socketUri: Uri.parse('wss://example.test/ws/voice'),
        ticketEndpoint: Uri.parse('https://example.test/api/auth/ws-ticket'),
        accessToken: 'secret',
      );
      expect(hits, 1);
      expect(uri.queryParameters['ticket'], 'tk');
    });
  });

  group('VoiceDictationService autoRefine', () {
    test('defaults to autoRefine=true, refines on final debounce, and commits refined text', () async {
      final settings = await _setupSettings();
      final mic = _FakeMicHarness();
      final channels = <_FakeChannel>[];
      final refineBodies = <Map<String, dynamic>>[];

      final service = VoiceDictationService(
        settings: settings,
        refineDebounce: const Duration(milliseconds: 20),
        finalGrace: const Duration(milliseconds: 200),
        pollInterval: const Duration(milliseconds: 10),
        httpClient: MockClient((req) async {
          if (req.url.path == '/api/auth/ws-ticket') {
            return http.Response('{"ticket":"t1","path":"/ws/voice"}', 200);
          }
          if (req.url.path == '/api/voice/refine') {
            refineBodies.add(
              Map<String, dynamic>.from(jsonDecode(req.body) as Map),
            );
            return http.Response(
              jsonEncode({'ok': true, 'text': '帮我看下这个接口。', 'ms': 120}),
              200,
              headers: {'content-type': 'application/json; charset=utf-8'},
            );
          }
          return http.Response('{}', 200);
        }),
        channelFactory: (_) {
          late final _FakeChannel ch;
          ch = _FakeChannel(
            onClientSend: (data) {
              if (data is! String) return;
              final msg = jsonDecode(data) as Map;
              if (msg['type'] == 'start') {
                Future<void>.microtask(
                  () => ch.sendJson({'type': 'ready', 'sampleRate': 16000}),
                );
              } else if (msg['type'] == 'stop') {
                Future<void>.microtask(
                  () => ch.sendJson({'type': 'done', 'text': '帮我看下这个接口'}),
                );
              }
            },
          );
          channels.add(ch);
          return ch;
        },
        micOpener: mic.open,
      );
      addTearDown(service.dispose);

      expect(service.autoRefine, isTrue);
      expect(await service.start(), isTrue);
      await Future<void>.delayed(Duration.zero);

      channels.first.sendJson({'type': 'final', 'text': '帮我看下这个接口'});
      await Future<void>.delayed(const Duration(milliseconds: 50));

      expect(refineBodies, hasLength(1));
      expect(refineBodies.first['raw'], '帮我看下这个接口');
      expect(service.refined, '帮我看下这个接口。');

      final result = await service.commit();
      expect(result.raw, '帮我看下这个接口');
      expect(result.refined, '帮我看下这个接口。');
      expect(result.text, '帮我看下这个接口。');
    });

    test('flushes pending debounce refine on commit and respects refineGrace timeout', () async {
      final settings = await _setupSettings();
      final mic = _FakeMicHarness();
      final channels = <_FakeChannel>[];
      var refineCalls = 0;

      final service = VoiceDictationService(
        settings: settings,
        refineDebounce: const Duration(seconds: 5),
        refineGrace: const Duration(milliseconds: 40),
        finalGrace: const Duration(milliseconds: 200),
        pollInterval: const Duration(milliseconds: 10),
        httpClient: MockClient((req) async {
          if (req.url.path == '/api/auth/ws-ticket') {
            return http.Response('{"ticket":"t1","path":"/ws/voice"}', 200);
          }
          if (req.url.path == '/api/voice/refine') {
            refineCalls++;
            // Simulate slow refine exceeding refineGrace.
            await Future<void>.delayed(const Duration(milliseconds: 200));
            return http.Response(
              jsonEncode({'ok': true, 'text': '迟到的润色'}),
              200,
              headers: {'content-type': 'application/json; charset=utf-8'},
            );
          }
          return http.Response('{}', 200);
        }),
        channelFactory: (_) {
          late final _FakeChannel ch;
          ch = _FakeChannel(
            onClientSend: (data) {
              if (data is! String) return;
              final msg = jsonDecode(data) as Map;
              if (msg['type'] == 'start') {
                Future<void>.microtask(
                  () => ch.sendJson({'type': 'ready', 'sampleRate': 16000}),
                );
              } else if (msg['type'] == 'stop') {
                Future<void>.microtask(
                  () => ch.sendJson({'type': 'done', 'text': '原始句子'}),
                );
              }
            },
          );
          channels.add(ch);
          return ch;
        },
        micOpener: mic.open,
      );
      addTearDown(service.dispose);

      expect(await service.start(), isTrue);
      await Future<void>.delayed(Duration.zero);

      channels.first.sendJson({'type': 'final', 'text': '原始句子'});
      await Future<void>.delayed(Duration.zero);
      expect(refineCalls, 0);

      // Commit immediately before debounce expires -> fires refine immediately,
      // times out after refineGrace, and falls back to raw transcript.
      final result = await service.commit();
      expect(refineCalls, 1);
      expect(result.raw, '原始句子');
      expect(result.text, '原始句子');
    });

    test('skips /api/voice/refine when autoRefine is explicitly false', () async {
      final settings = await _setupSettings();
      final mic = _FakeMicHarness();
      final channels = <_FakeChannel>[];
      var refineCalls = 0;

      final service = VoiceDictationService(
        settings: settings,
        autoRefine: false,
        refineDebounce: const Duration(milliseconds: 10),
        finalGrace: const Duration(milliseconds: 200),
        pollInterval: const Duration(milliseconds: 10),
        httpClient: MockClient((req) async {
          if (req.url.path == '/api/auth/ws-ticket') {
            return http.Response('{"ticket":"t1","path":"/ws/voice"}', 200);
          }
          if (req.url.path == '/api/voice/refine') {
            refineCalls++;
            return http.Response('{"ok":true,"text":"不应调用"}', 200);
          }
          return http.Response('{}', 200);
        }),
        channelFactory: (_) {
          late final _FakeChannel ch;
          ch = _FakeChannel(
            onClientSend: (data) {
              if (data is! String) return;
              final msg = jsonDecode(data) as Map;
              if (msg['type'] == 'start') {
                Future<void>.microtask(
                  () => ch.sendJson({'type': 'ready', 'sampleRate': 16000}),
                );
              } else if (msg['type'] == 'stop') {
                Future<void>.microtask(
                  () => ch.sendJson({'type': 'done', 'text': '原话直出'}),
                );
              }
            },
          );
          channels.add(ch);
          return ch;
        },
        micOpener: mic.open,
      );
      addTearDown(service.dispose);

      expect(await service.start(), isTrue);
      await Future<void>.delayed(Duration.zero);

      channels.first.sendJson({'type': 'final', 'text': '原话直出'});
      await Future<void>.delayed(const Duration(milliseconds: 40));

      final result = await service.commit();
      expect(refineCalls, 0);
      expect(result.refined, isEmpty);
      expect(result.text, '原话直出');
    });
  });
}
