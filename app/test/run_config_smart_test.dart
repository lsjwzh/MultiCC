import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/widgets/run_config/run_config_presets.dart';
import 'package:multicc_app/widgets/run_config/run_config_sheet.dart';
import 'package:multicc_app/widgets/run_config/run_config_wire.dart';

// 智能切换（providerSelection.routing.provider == 'smart'）在 App 侧的契约：
// DTO 往返、buildAutoSelection 的 wire 形状、官方预设「全局智能」的解析与套用，
// 以及「用 App 重新保存一次全局智能会话不丢字段」。

class _Captured {
  RunConfigOutcome? value;
}

Future<void> _open(
  WidgetTester tester,
  RunConfigSheet sheet,
  _Captured out,
) async {
  await tester.pumpWidget(
    MaterialApp(
      home: Scaffold(
        body: Builder(
          builder: (context) => ElevatedButton(
            key: const Key('open-run-config-smart'),
            onPressed: () async {
              out.value = await showModalBottomSheet<RunConfigOutcome>(
                context: context,
                isScrollControlled: true,
                builder: (_) => sheet,
              );
            },
            child: const Text('open'),
          ),
        ),
      ),
    ),
  );
  await tester.tap(find.byKey(const Key('open-run-config-smart')));
  await tester.pumpAndSettle();
}

Future<void> _save(WidgetTester tester) async {
  final save = find.widgetWithText(ElevatedButton, '保存');
  await tester.ensureVisible(save);
  await tester.tap(save);
  await tester.pumpAndSettle();
}

const _providers = <Map<String, dynamic>>[
  {
    'id': 'cheap',
    'name': '便宜线',
    'protocol': 'anthropic',
    'modelOptions': ['glm-4.5-flash'],
  },
  {
    'id': 'strong',
    'name': '主力线',
    'protocol': 'anthropic',
    'modelOptions': ['glm-5.2'],
  },
];

const _providers3 = <Map<String, dynamic>>[
  ..._providers,
  {
    'id': 'backup',
    'name': '备用线',
    'protocol': 'anthropic',
    'modelOptions': ['glm-4.5'],
  },
];

const _officialRaw = <String, dynamic>{
  'id': officialGlobalSmartPresetId,
  'name': officialGlobalSmartPresetName,
  'official': true,
  'protocol': 'anthropic',
  'pick': 'smart',
  'tiering': 'intelligence',
  'poolMode': 'exclude',
  'candidates': <Map<String, dynamic>>[],
};

http.Response _json(int status, Object body) => http.Response(
  jsonEncode(body),
  status,
  headers: {'content-type': 'application/json'},
);

Future<SettingsService> _settingsWith(
  List<Map<String, dynamic>> presets,
) async {
  SharedPreferences.setMockInitialValues({
    'multicc_host': 'http://server.example',
    'multicc_token': 'secret',
    runConfigPresetKey: jsonEncode(presets),
  });
  return SettingsService.getInstance();
}

/// 预设接口 + 目录接口的最小桩：merge/presets 回显，providers 返回 [_providers]。
MockClient _presetClient({
  required List<Map<String, dynamic>> providers,
  required List<http.Request> puts,
}) => MockClient((request) async {
  if (request.method == 'GET') {
    return _json(200, {'providers': providers, 'efforts': <String, dynamic>{}});
  }
  final body = request.body.isEmpty
      ? const <String, dynamic>{}
      : jsonDecode(request.body) as Map<String, dynamic>;
  if (request.method == 'PUT') puts.add(request);
  return _json(200, {'ok': true, 'presets': body['presets'] ?? const []});
});

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUp(resetRunConfigPresetCatalogForTest);

  test('(1) smart routing 的 8 个字段 JSON 往返保真', () {
    const routing = SessionProviderRouting(
      provider: 'smart',
      tiering: 'intelligence',
      evaluator: 'jev',
      preference: 'quota_saver',
      allowAutoEffort: false,
      reevalIntervalMs: 3600000,
      customRules: '优先用完中转站额度',
      poolMode: 'exclude',
      excludedProviders: ['claude:later', 'codex:backup'],
    );
    const selection = SessionProviderSelection(
      protocol: 'anthropic',
      candidates: [
        SessionProviderCandidate(
          providerId: 'cheap',
          priority: 1,
          cli: 'claude',
          autoModel: true,
          effort: 'auto',
        ),
        SessionProviderCandidate(
          providerId: 'strong',
          priority: 2,
          cli: 'claude',
          autoModel: true,
          effort: 'auto',
        ),
      ],
      maxAttempts: 2,
      routing: routing,
      cliSwitch: 'routing',
    );

    final json = selection.toJson();
    final parsed = parseProviderSelection(json)!;
    final saved = parsed.toJson();
    expect(saved, json, reason: '手机保存必须逐字段保真');
    final route = saved['routing'] as Map;
    expect(route['provider'], 'smart');
    expect(route['tiering'], 'intelligence');
    expect(route['evaluator'], 'jev');
    expect(route['preference'], 'quota_saver');
    expect(route['allowAutoEffort'], isFalse);
    expect(route['reevalIntervalMs'], 3600000);
    expect(route['customRules'], '优先用完中转站额度');
    expect(route['poolMode'], 'exclude');
    expect(route['excludedProviders'], ['claude:later', 'codex:backup']);

    // 非 smart 的旧块一个智能键都不长出来（absent 不写）。
    const legacy = SessionProviderRouting(
      onUnknown: 'strong',
      tiers: ['t1', 't2'],
    );
    final legacyJson = legacy.toJson();
    for (final key in [
      'evaluator',
      'preference',
      'allowAutoEffort',
      'reevalIntervalMs',
      'customRules',
      'poolMode',
      'excludedProviders',
    ]) {
      expect(legacyJson.containsKey(key), isFalse, reason: key);
    }
  });

  test('(4) buildAutoSelection · smart：契约形状 + 排除过滤', () {
    final result = buildAutoSelection(
      AutoWireInput(
        sessionLane: 'claude',
        rows: [
          RunPoolRow(lane: 'claude', providerId: 'a'),
          RunPoolRow(lane: 'claude', providerId: 'b'),
          RunPoolRow(lane: 'claude', providerId: 'c'),
        ],
        pickOrder: RunPickOrder.smart,
        tiering: RunTiering.jev,
        maxAttempts: 2,
        sticky: true,
        allowCrossTrust: false,
        previousRouting: null,
        smartPreference: 'quality',
        evaluator: 'local',
        allowAutoEffort: true,
        reevalIntervalMs: 3600000,
        customRules: '这段在 local 下不该写',
        poolMode: 'exclude',
        excludedProviders: const ['claude:b'],
      ),
    );
    expect(result.ok, isTrue);
    final json = result.selection!.toJson();
    expect(json['cliSwitch'], 'routing');
    final routing = json['routing'] as Map;
    expect(routing['provider'], 'smart');
    expect(routing['tiering'], 'intelligence');
    expect(routing['evaluator'], 'local');
    expect(routing['preference'], 'quality');
    expect(routing['allowAutoEffort'], isTrue);
    expect(routing['reevalIntervalMs'], 3600000);
    expect(routing.containsKey('customRules'), isFalse, reason: 'local 不写规则');
    expect(routing['poolMode'], 'exclude');
    expect(routing['excludedProviders'], ['claude:b']);
    expect(routing['tiers'], isEmpty);
    final candidates = json['candidates'] as List;
    expect(
      candidates.map((item) => (item as Map)['providerId']),
      ['a', 'c'],
      reason: '排除模式 = 全部原始线路 − 已排除',
    );
    for (final item in candidates) {
      final candidate = item as Map;
      expect(candidate['autoModel'], isTrue);
      expect(candidate['effort'], 'auto');
      expect(candidate['model'], isNull);
      expect(candidate.containsKey('tier'), isFalse);
    }
    expect(result.selection!.maxAttempts, 2);

    // allowAutoEffort == false：候选不写 effort。
    final noEffort = buildAutoSelection(
      AutoWireInput(
        sessionLane: 'claude',
        rows: [
          RunPoolRow(lane: 'claude', providerId: 'a'),
          RunPoolRow(lane: 'claude', providerId: 'b'),
        ],
        pickOrder: RunPickOrder.smart,
        tiering: RunTiering.jev,
        maxAttempts: 2,
        sticky: true,
        allowCrossTrust: false,
        previousRouting: null,
        allowAutoEffort: false,
      ),
    );
    expect(noEffort.ok, isTrue);
    for (final item in noEffort.selection!.toJson()['candidates'] as List) {
      expect((item as Map).containsKey('effort'), isFalse);
      expect(item['autoModel'], isTrue);
    }
  });

  test('(3a) 官方「全局智能」空候选能被解析，toJson 写 smart 字段', () {
    final raw = <String, dynamic>{
      'id': officialGlobalSmartPresetId,
      'name': officialGlobalSmartPresetName,
      'official': true,
      'protocol': 'anthropic',
      'pick': 'smart',
      'tiering': 'intelligence',
      'poolMode': 'exclude',
      'smartPreference': 'quality',
      'evaluator': 'local',
      'allowAutoEffort': false,
      'reevalIntervalMs': 0,
      'customRules': 'local 下不写',
      'excludedProviders': ['claude:skip'],
      'candidates': const <Map<String, dynamic>>[],
    };
    final preset = RunConfigPreset.fromJson(raw);
    expect(preset, isNotNull);
    expect(preset!.isSmart, isTrue);
    expect(preset.pickOrder, RunPickOrder.smart);
    expect(preset.rows, isEmpty);
    expect(preset.poolMode, 'exclude');
    expect(preset.smartPreference, 'quality');
    expect(preset.evaluator, 'local');
    expect(preset.allowAutoEffort, isFalse);
    expect(preset.reevalIntervalMs, 0);
    expect(preset.excludedProviders, ['claude:skip']);

    final json = preset.toJson();
    expect(json['pick'], 'smart');
    expect(json['tiering'], 'intelligence');
    expect(json['smartPreference'], 'quality');
    expect(json['evaluator'], 'local');
    expect(json['allowAutoEffort'], isFalse);
    expect(json['reevalIntervalMs'], 0);
    expect(json.containsKey('customRules'), isFalse, reason: 'local 不写规则');
    expect(json['poolMode'], 'exclude');
    expect(json['excludedProviders'], ['claude:skip']);
    expect(json['candidates'], isEmpty);

    // 排除模式（非官方）的空候选也放行，与 Web readPresetStore 一致。
    final exclude = RunConfigPreset.fromJson({
      'id': 'p-exclude',
      'name': '只排除',
      'protocol': 'anthropic',
      'pick': 'smart',
      'poolMode': 'exclude',
      'candidates': const <Map<String, dynamic>>[],
    });
    expect(exclude, isNotNull);
    expect(exclude!.isSmart, isTrue);
  });

  testWidgets('(2) 智能会话经面板 seed 后原样保存：tiering 仍是 intelligence', (tester) async {
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: _providers,
        provider: 'cheap',
        model: 'glm-4.5-flash',
        effort: 'medium',
        providerSelection: SessionProviderSelection(
          protocol: 'anthropic',
          candidates: [
            SessionProviderCandidate(
              providerId: 'cheap',
              priority: 1,
              cli: 'claude',
              autoModel: true,
              effort: 'auto',
            ),
            SessionProviderCandidate(
              providerId: 'strong',
              priority: 2,
              cli: 'claude',
              autoModel: true,
              effort: 'auto',
            ),
          ],
          maxAttempts: 2,
          routing: SessionProviderRouting(
            provider: 'smart',
            tiering: 'intelligence',
            evaluator: 'jev',
            preference: 'quota_saver',
            allowAutoEffort: true,
            reevalIntervalMs: 3600000,
            customRules: '先便宜后主力',
            poolMode: 'exclude',
            excludedProviders: ['claude:later'],
          ),
          cliSwitch: 'routing',
        ),
      ),
      out,
    );

    // 智能切换被识别成「怎么挑 = 智能切换」，不是 jev 难度档。
    expect(find.byKey(const ValueKey('run-order-smart')), findsOneWidget);
    expect(find.byKey(const ValueKey('run-smart-rules')), findsOneWidget);

    await _save(tester);
    final saved = out.value?.providerSelection;
    expect(saved, isNotNull);
    final routing = saved!.routing!;
    expect(routing.provider, 'smart');
    expect(routing.tiering, 'intelligence', reason: '不能被改写成 price');
    expect(routing.evaluator, 'jev');
    expect(routing.preference, 'quota_saver');
    expect(routing.allowAutoEffort, isTrue);
    expect(routing.reevalIntervalMs, 3600000);
    expect(routing.customRules, '先便宜后主力');
    expect(routing.poolMode, 'exclude');
    expect(routing.excludedProviders, ['claude:later']);
    expect(saved.cliSwitch, 'routing');
    expect(saved.candidates, hasLength(2));
    for (final candidate in saved.candidates) {
      expect(candidate.autoModel, isTrue);
      expect(candidate.effort, 'auto');
      expect(candidate.model, isNull);
    }
  });

  testWidgets('(3b) 官方预设「全局智能」能被套用并保存成 smart 契约', (tester) async {
    SharedPreferences.setMockInitialValues({
      runConfigPresetKey: jsonEncode([
        {
          'id': officialGlobalSmartPresetId,
          'name': officialGlobalSmartPresetName,
          'official': true,
          'protocol': 'anthropic',
          'pick': 'smart',
          'tiering': 'intelligence',
          'poolMode': 'exclude',
          'smartPreference': 'quality',
          'evaluator': 'local',
          'reevalIntervalMs': 0,
          'excludedProviders': ['claude:skip'],
          'candidates': const <Map<String, dynamic>>[],
        },
      ]),
    });
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: _providers,
        provider: 'cheap',
        model: '',
        effort: '',
      ),
      out,
    );
    await tester.tap(find.byKey(const Key('run-mode-auto')));
    await tester.pumpAndSettle();

    final choose = find.byKey(const Key('run-preset-choose'));
    await tester.ensureVisible(choose);
    await tester.pumpAndSettle();
    await tester.tap(choose);
    await tester.pumpAndSettle();
    await tester.tap(
      find.byKey(const Key('run-preset-official:global-smart')),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.widgetWithText(FilledButton, '套用'));
    await tester.pumpAndSettle();

    await _save(tester);
    final saved = out.value?.providerSelection;
    expect(saved, isNotNull);
    final routing = saved!.routing!;
    expect(routing.provider, 'smart');
    expect(routing.tiering, 'intelligence');
    expect(routing.evaluator, 'local');
    expect(routing.preference, 'quality');
    expect(routing.reevalIntervalMs, 0);
    expect(routing.poolMode, 'exclude');
    expect(routing.excludedProviders, ['claude:skip']);
    expect(routing.customRules, isNull);
    expect(saved.cliSwitch, 'routing');
    expect(
      saved.candidates.map((candidate) => candidate.providerId),
      ['cheap', 'strong'],
      reason: '空候选展开成除排除外的全部原始线路',
    );
    for (final candidate in saved.candidates) {
      expect(candidate.autoModel, isTrue);
      expect(candidate.effort, 'auto');
    }
  });

  Future<void> flush(WidgetTester tester) async {
    await tester.runAsync(() => Future<void>.delayed(Duration.zero));
    await tester.pumpAndSettle();
  }

  Future<void> applyPreset(WidgetTester tester, String id) async {
    await tester.tap(find.byKey(const Key('run-mode-auto')));
    await tester.pumpAndSettle();
    final choose = find.byKey(const Key('run-preset-choose'));
    await tester.ensureVisible(choose);
    await tester.pumpAndSettle();
    await tester.tap(choose);
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(Key('run-preset-$id')));
    await tester.pumpAndSettle();
    await tester.tap(find.widgetWithText(FilledButton, '套用'));
    await tester.pumpAndSettle();
  }

  testWidgets('(3c) 官方预设改规则/排除后保存 → 推送官方覆盖层', (tester) async {
    final settings = await _settingsWith([_officialRaw]);
    final puts = <http.Request>[];
    final client = _presetClient(providers: _providers3, puts: puts);
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: _providers3,
        provider: 'cheap',
        model: '',
        effort: '',
        settings: settings,
        httpClient: client,
      ),
      out,
    );

    await applyPreset(tester, officialGlobalSmartPresetId);
    await tester.enterText(
      find.byKey(const ValueKey('run-smart-rules')),
      '优先官方线路',
    );
    await tester.pumpAndSettle();
    final exclude = find.byKey(const Key('run-smart-exclude-claude:cheap'));
    await tester.ensureVisible(exclude);
    await tester.pumpAndSettle();
    await tester.tap(exclude);
    await tester.pumpAndSettle();

    await _save(tester);
    await flush(tester);

    expect(puts, isNotEmpty, reason: '面板保存要把官方覆盖层推到服务端');
    final body = jsonDecode(puts.last.body) as Map<String, dynamic>;
    final presets = body['presets'] as List;
    final official = presets.first as Map;
    expect(official['id'], officialGlobalSmartPresetId);
    expect(official['official'], isTrue);
    expect(official['savedAt'], isA<int>());
    expect(official['savedAt'] as int, greaterThan(0));
    expect(official['customRules'], '优先官方线路');
    expect(official['excludedProviders'], ['claude:cheap']);
    expect(official.containsKey('smartPreference'), isFalse);
    expect(official.containsKey('evaluator'), isFalse);
    expect(official['candidates'], isNull, reason: '其余形态以内置基准为准');

    // 官方条目不留在本机用户表。
    final prefs = await SharedPreferences.getInstance();
    final raw = jsonDecode(prefs.getString(runConfigPresetKey)!) as List;
    expect(
      raw.where((item) => item is Map && isOfficialRunConfigPreset(item)),
      isEmpty,
    );
  });

  testWidgets('(3d) 普通用户预设保存不推送官方条目', (tester) async {
    final userPreset = <String, dynamic>{
      'id': 'p-user',
      'name': '日常',
      'protocol': 'anthropic',
      'pick': 'order',
      'tiering': 'price',
      'maxAttempts': 2,
      'sticky': true,
      'savedAt': 1,
      'candidates': [
        {
          'providerId': 'cheap',
          'cli': 'claude',
          'model': 'glm-4.5-flash',
          'priority': 1,
        },
        {
          'providerId': 'strong',
          'cli': 'claude',
          'model': 'glm-5.2',
          'priority': 2,
        },
      ],
    };
    final settings = await _settingsWith([userPreset]);
    final puts = <http.Request>[];
    final client = _presetClient(providers: _providers, puts: puts);
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: _providers,
        provider: 'cheap',
        model: '',
        effort: '',
        settings: settings,
        httpClient: client,
      ),
      out,
    );

    await applyPreset(tester, 'p-user');
    await _save(tester);
    await flush(tester);

    expect(out.value?.providerSelection, isNotNull);
    expect(puts, isEmpty, reason: '普通预设不是机器级覆盖层');
  });

  testWidgets('(3e) 全部恢复默认 → 只推 savedAt 的清空条目', (tester) async {
    final settings = await _settingsWith([_officialRaw]);
    final puts = <http.Request>[];
    final client = _presetClient(providers: _providers, puts: puts);
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: _providers,
        provider: 'cheap',
        model: '',
        effort: '',
        settings: settings,
        httpClient: client,
      ),
      out,
    );

    await applyPreset(tester, officialGlobalSmartPresetId);
    await _save(tester);
    await flush(tester);

    expect(puts, isNotEmpty);
    final body = jsonDecode(puts.last.body) as Map<String, dynamic>;
    final official = (body['presets'] as List).first as Map;
    expect(official['id'], officialGlobalSmartPresetId);
    expect(official['savedAt'] as int, greaterThan(0));
    expect(
      official.keys.toSet(),
      {'id', 'name', 'official', 'savedAt'},
      reason: '默认值不写，服务端据此清空覆盖层',
    );
  });
}
