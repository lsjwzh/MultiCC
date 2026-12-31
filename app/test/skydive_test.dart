import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/services/skydive_service.dart';
import 'package:multicc_app/widgets/skydive_floating_pill.dart';
import 'package:multicc_app/widgets/skydive_onboarding_sheet.dart';
import 'package:shared_preferences/shared_preferences.dart';

void main() {
  late SettingsService settings;

  setUp(() async {
    SharedPreferences.setMockInitialValues({
      'multicc_host': 'http://localhost',
      'multicc_token': 'test-token',
    });
    settings = SettingsService.current ?? await SettingsService.getInstance();
  });

  test('encodes and decodes the eight-byte big-endian PCM header', () {
    final pcm = Uint8List.fromList([1, 2, 0xff, 0]);
    final encoded = SkydiveBinaryFrame.encode(
      kind: 2,
      codec: 2,
      genId: 0x1234,
      seq: 0x01020304,
      pcm: pcm,
    );
    expect(encoded.sublist(0, 8), [2, 2, 0x12, 0x34, 1, 2, 3, 4]);
    final decoded = SkydiveBinaryFrame.decode(encoded);
    expect(decoded, isNotNull);
    expect(decoded!.kind, 2);
    expect(decoded.codec, 2);
    expect(decoded.genId, 0x1234);
    expect(decoded.seq, 0x01020304);
    expect(decoded.pcm, pcm);
  });

  test('keeps 600ms and flushes the newest 500ms pre-roll', () {
    final buffer = SkydivePreRollBuffer();
    buffer.add(Uint8List.fromList(List<int>.filled(19200, 1)));
    buffer.add(Uint8List.fromList(List<int>.filled(640, 2)));
    expect(buffer.length, 19200);
    final flushed = buffer.drain(maxBytes: 16000);
    expect(flushed, hasLength(16000));
    expect(flushed.first, 1);
    expect(flushed.last, 2);
    expect(buffer.length, 0);
  });

  test('drops audio from generations cut by barge-in', () {
    final filter = SkydiveGenerationFilter();
    filter.cut(7);
    expect(filter.accepts(7), isFalse);
    expect(filter.accepts(6), isFalse);
    expect(filter.accepts(8), isTrue);
  });

  testWidgets('onboarding renders three steps and reuses a credential', (
    tester,
  ) async {
    final client = MockClient((request) async {
      if (request.url.path.endsWith('/readiness')) {
        return http.Response(
          jsonEncode({
            'ok': true,
            'ready': false,
            'missing': ['screenRecording'],
            'agent': {
              'installed': true,
              'running': true,
              'accessibility': true,
            },
            'config': {'omniProvider': 'dashscope'},
            'reusableCredentials': [
              {'id': 'cred-1', 'provider': 'dashscope', 'label': '工作 Key'},
            ],
            'usage': {},
          }),
          200,
          headers: {'content-type': 'application/json; charset=utf-8'},
        );
      }
      return http.Response(
        jsonEncode({'omniProvider': 'dashscope'}),
        200,
        headers: {'content-type': 'application/json; charset=utf-8'},
      );
    });
    final service = SkydiveService(settings: settings, httpClient: client);
    addTearDown(service.dispose);
    await service.fetchReadiness();
    await tester.pumpWidget(
      MaterialApp(home: SkydiveOnboardingSheet(service: service)),
    );
    await tester.pumpAndSettle();
    expect(service.readinessData?.reusableCredentials, hasLength(1));
    expect(find.text('1/3'), findsOneWidget);
    await tester.tap(find.text('下一步，选择实时模型'));
    await tester.pump();
    expect(find.text('2/3'), findsOneWidget);
    expect(find.textContaining('检测到已有密钥'), findsOneWidget);
    await tester.tap(find.textContaining('检测到已有密钥'));
    await tester.pump();
    expect(find.text('已选择已有密钥'), findsOneWidget);
  });

  testWidgets('floating pill shows the high-risk confirmation banner', (
    tester,
  ) async {
    final service = SkydiveService(
      settings: settings,
      httpClient: MockClient((_) async => http.Response('{}', 200)),
    );
    addTearDown(service.dispose);
    service.confirmId = 'confirm-1';
    service.confirmLabel = '删除远端文件';
    await tester.pumpWidget(
      MaterialApp(
        home: Stack(
          children: [SkydiveFloatingPill(settings: settings, service: service)],
        ),
      ),
    );
    expect(find.text('删除远端文件'), findsOneWidget);
    expect(find.text('确认执行'), findsOneWidget);
    expect(find.text('取消'), findsOneWidget);
  });
}
