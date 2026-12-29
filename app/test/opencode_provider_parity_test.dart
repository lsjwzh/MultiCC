import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/services/commandcode_grok_models_service.dart';
import 'package:multicc_app/services/live_model_catalog.dart';
import 'package:multicc_app/services/manage_service.dart';
import 'package:multicc_app/services/native_vendor_service.dart';
import 'package:multicc_app/services/opencode_models_service.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/widgets/run_config/run_config_lanes.dart';
import 'package:multicc_app/widgets/run_config/run_config_sheet.dart';
import 'package:multicc_app/widgets/run_config/run_config_wire.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test(
    'provider request uses the same CLI compatibility filter as Web',
    () async {
      SharedPreferences.setMockInitialValues({
        'multicc_host': 'http://server.example',
        'multicc_token': 'token',
      });
      final settings = await SettingsService.getInstance();
      late http.Request captured;
      final service = ManageService(
        settings: settings,
        httpClient: MockClient((request) async {
          captured = request;
          return http.Response(
            jsonEncode({'providers': [], 'defaults': {}}),
            200,
            headers: {'content-type': 'application/json'},
          );
        }),
      );

      await service.fetchProvidersForCli('opencode');

      expect(captured.url.path, '/api/providers');
      expect(captured.url.queryParameters, {'cli': 'opencode'});
    },
  );

  testWidgets(
    'picker includes both managed pools and OpenCode-native providers',
    (tester) async {
      final providers = mergeOpenCodeNativeProviders(
        const [
          {
            'id': 'claude-relay',
            'name': 'Anthropic Relay',
            'appType': 'claude',
            'modelOptions': ['claude-sonnet'],
          },
          {
            'id': 'codex-relay',
            'name': 'OpenAI Relay',
            'appType': 'codex',
            'modelOptions': ['gpt-5'],
          },
        ],
        const [
          OpenCodeModel(
            provider: 'opencode',
            model: 'big-pickle',
            label: 'opencode/big-pickle (OpenCode Zen)',
          ),
          OpenCodeModel(
            provider: 'opencodego',
            model: 'kimi-k2.5',
            label: 'opencodego/kimi-k2.5',
          ),
        ],
      );
      RunConfigOutcome? result;
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: Builder(
              builder: (context) => ElevatedButton(
                key: const Key('open'),
                onPressed: () async {
                  result = await showModalBottomSheet<RunConfigOutcome>(
                    context: context,
                    isScrollControlled: true,
                    builder: (_) => RunConfigSheet(
                      cli: SessionCli.opencode,
                      providers: providers,
                      provider: '',
                      model: 'opencode/big-pickle',
                      effort: '',
                    ),
                  );
                },
                child: const Text('open'),
              ),
            ),
          ),
        ),
      );

      await tester.tap(find.byKey(const Key('open')));
      await tester.pumpAndSettle();
      expect(find.textContaining('OpenCode Zen'), findsOneWidget);

      final linePicker = find.byType(DropdownButtonFormField<String>).first;
      await tester.ensureVisible(linePicker);
      await tester.pumpAndSettle();
      await tester.tap(linePicker);
      await tester.pumpAndSettle();
      expect(find.textContaining('Anthropic Relay'), findsWidgets);
      expect(find.textContaining('OpenAI Relay'), findsWidgets);
      expect(find.textContaining('OpenCode Go'), findsWidgets);
      await tester.tap(find.textContaining('OpenCode Zen').last);
      await tester.pumpAndSettle();

      final save = find.widgetWithText(ElevatedButton, '保存');
      await tester.ensureVisible(save);
      await tester.tap(save);
      await tester.pumpAndSettle();

      expect(result, isNotNull);
      expect(result!.provider, isEmpty);
      expect(result!.model, 'opencode/big-pickle');
      expect(result!.providerLabel, 'OpenCode Zen');
    },
  );

  test('内置执行器读取的本机源只挂 builtin 车道', () {
    for (final id in ['builtin-opencode-go', 'builtin-commandcode']) {
      expect(lanesForLine({
        'id': id,
        'builtinSource': true,
        'protocol': 'openai_responses',
      }), ['builtin']);
    }
  });

  test('Command Code 的厂商原生线路只挂 commandcode 车道', () {
    final merged = mergeCommandCodeNativeProviders(const [], const [
      LiveModel('deepseek/deepseek-v4-flash', 'deepseek/deepseek-v4-flash'),
      LiveModel('claude-sonnet-5-5', 'claude-sonnet-5-5'),
    ]);
    final line = merged.single;
    expect(line['id'], commandCodeNativeProviderId);
    expect(line['nativeCommandCode'], true);
    expect(line['modelOptions'], contains('deepseek/deepseek-v4-flash'));
    expect(isCommandCodeNativeProvider(commandCodeNativeProviderId), isTrue);
    expect(lanesForLine(line), const ['commandcode']);
  });

  test('厂商原生线路覆盖 WorkBuddy / Qoder，并且只挂自己的车道', () {
    for (final cli in vendorNativeClis) {
      final id = vendorNativeProviderId(cli);
      expect(isVendorNativeProvider(id), isTrue, reason: cli);
      expect(vendorNativeProviderOf(id), cli, reason: cli);
      expect(lanesForLine({'id': id}), [cli], reason: cli);
    }
    final workbuddy = mergeVendorNativeProviders('codebuddy', const []);
    expect(workbuddy.single['id'], 'codebuddy-native:codebuddy');
    expect(workbuddy.single['nativeVendor'], true);
    expect(workbuddy.single['name'], 'WorkBuddy');
  });
}
