// 「运行配置」面板（app/lib/widgets/run_config/）—— 以前分成换道面板 +
// AI 配置药丸的那两件事现在只有这一个入口。这里钉的是**面板本身**：两段控制、
// 固定一条的交回值、自动挑选的线路池与两条车道规则（行车道菜单 / 添加线路只列
// OpenCode 自己的原生线路）、无效遗留行的黄标，以及 chip 上那几句话。
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:provider/provider.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/providers/chat_provider.dart';
import 'package:multicc_app/providers/session_manager.dart';
import 'package:multicc_app/services/quota_service.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/theme.dart';
import 'package:multicc_app/widgets/run_config/run_chip.dart';
import 'package:multicc_app/widgets/run_config/run_config_models.dart';
import 'package:multicc_app/widgets/run_config/run_config_presets.dart';
import 'package:multicc_app/widgets/run_config/run_config_sheet.dart';
import 'package:multicc_app/widgets/run_config/run_config_wire.dart';
import 'package:multicc_app/widgets/run_config/run_labels.dart';

http.Response _json(int status, Object body) => http.Response(
  jsonEncode(body),
  status,
  headers: {'content-type': 'application/json'},
);

/// 面板交回来的那份结果（异步写入，测试末尾读）。
class _Captured {
  RunConfigOutcome? value;
}

/// 弹面板。返回值写入 [out]；面板关掉之后由调用方读。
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
            key: const Key('open-run-config'),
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
  await tester.tap(find.byKey(const Key('open-run-config')));
  await tester.pumpAndSettle();
}

Future<void> _save(WidgetTester tester) async {
  final save = find.widgetWithText(ElevatedButton, '保存');
  await tester.ensureVisible(save);
  await tester.tap(save);
  await tester.pumpAndSettle();
}

const _claudeProviders = <Map<String, dynamic>>[
  {
    'id': 'official',
    'name': '官方',
    'protocol': 'anthropic',
    'builtinOfficial': true,
    'modelOptions': ['claude-opus-5', 'claude-sonnet-5'],
  },
  {
    'id': 'relay',
    'name': 'Zhipu',
    'protocol': 'anthropic',
    'modelOptions': ['glm-5.2'],
  },
];

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => I18n.init('zh'));

  // 这些用例点的是面板上别的控件，把「首次引导已经看过」当成默认前提：引导
  // 卡片会把面板顺手滚到子 agent 那一块，和它们要点的顶部控件无关。引导本身
  // 由下面专问专测（那里会重新清掉这个 key）。
  setUp(() {
    SharedPreferences.setMockInitialValues({runConfigSubagentGuideKey: true});
    // 预设名缓存是进程内的：上一个用例存下的预设不能让下一个用例的池子被认名。
    resetRunConfigPresetCatalogForTest();
  });

  Future<SettingsService> settings({String host = 'http://127.0.0.1:1'}) async {
    SharedPreferences.setMockInitialValues({
      'multicc_host': host,
      'multicc_token': '',
      runConfigSubagentGuideKey: true,
    });
    return SettingsService.getInstance();
  }

  testWidgets('Grok 与 Antigravity 并列可选，切到 Antigravity 显示独立账号选择器', (tester) async {
    final out = _Captured();
    await _open(tester, const RunConfigSheet(
      cli: SessionCli.grok,
      providers: [], provider: '', model: '', effort: '',
      cliAvailability: {SessionCli.agy: true},
    ), out);
    expect(find.byKey(const Key('run-cli-option-grok')), findsOneWidget);
    final agy = find.byKey(const Key('run-cli-option-agy'));
    expect(agy, findsOneWidget);
    await tester.tap(agy);
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('run-agy-account-picker')), findsOneWidget);
    expect(find.byKey(const Key('run-providerless-note')), findsNothing);
  });

  testWidgets('窄屏键盘展开时保存仍可点，旧会话不重复显示 CLI', (tester) async {
    tester.view.physicalSize = const Size(320, 600);
    tester.view.devicePixelRatio = 1;
    tester.view.viewInsets = const FakeViewPadding(bottom: 260);
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    addTearDown(tester.view.resetViewInsets);
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: _claudeProviders,
        provider: 'relay',
        model: '',
        effort: 'medium',
        cliAvailability: {
          SessionCli.claude: true,
          SessionCli.codex: true,
        },
      ),
      out,
    );
    expect(tester.takeException(), isNull);
    // 一个产品只有一条聊天车道：当前这条只出现一次，不再有并排的旧 id。
    expect(find.byKey(const Key('run-cli-option-claude')), findsOneWidget);
    expect(find.byKey(const Key('run-cli-option-claude-exp')), findsNothing);
    expect(find.textContaining('Agent SDK'), findsNothing);
    expect(find.textContaining('App Server'), findsNothing);
    final save = find.widgetWithText(ElevatedButton, '保存');
    expect(save.hitTestable(), findsOneWidget);
    await tester.tap(save);
    await tester.pumpAndSettle();
    expect(out.value?.switchToCli, isNull);
    expect(out.value?.provider, 'relay');
  });

  // ── 固定一条 ────────────────────────────────────────────────────────────

  testWidgets('固定一条：线路、模型、推理强度一起交回去', (tester) async {
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: _claudeProviders,
        provider: 'relay',
        model: '',
        effort: 'medium',
      ),
      out,
    );

    // 两段控制默认落在「固定一条」，面板上只有一条主线（没有线路池那一堆）。
    expect(find.text('运行配置'), findsOneWidget);
    expect(find.byKey(const Key('run-mode-fixed')), findsOneWidget);
    expect(find.byKey(const Key('run-order-order')), findsNothing);
    expect(find.byKey(const Key('run-cli-option-claude')), findsOneWidget);
    // 用不了的车道折在「未安装的 N 个」底下，点开才铺出来。
    expect(find.byKey(const Key('run-cli-option-codex')), findsNothing);
    expect(find.byKey(const Key('run-cli-unavailable-toggle')), findsOneWidget);
    await tester.tap(find.byKey(const Key('run-cli-unavailable-toggle')));
    await tester.pumpAndSettle();
    // chat 里 codex 就是常驻 App Server 那条。
    expect(find.byKey(const Key('run-cli-option-codex')), findsOneWidget);

    // 模型下拉：线路自带的候选 + 「自定义…」。面板比测试窗口高，先滚到它。
    final modelPicker = find.byType(DropdownButtonFormField<String>).at(1);
    await tester.ensureVisible(modelPicker);
    await tester.pumpAndSettle();
    await tester.tap(modelPicker);
    await tester.pumpAndSettle();
    expect(find.text('自定义…'), findsWidgets);
    await tester.tap(find.text('glm-5.2').last);
    await tester.pumpAndSettle();

    // 强度是一排短段：claude 有 low/medium/high/xhigh 四档。
    for (final key in const [
      'run-effort-low',
      'run-effort-medium',
      'run-effort-high',
      'run-effort-xhigh',
      'run-effort-max',
    ]) {
      expect(find.byKey(Key(key)), findsOneWidget);
    }
    expect(find.byKey(const Key('run-effort-ultracode')), findsNothing);
    final workflow = find.text('Claude 动态工作流');
    final subtasks = find.text('多用子任务');
    await tester.ensureVisible(workflow);
    await tester.tap(workflow);
    await tester.ensureVisible(subtasks);
    await tester.tap(subtasks);
    final medium = find.byKey(const Key('run-effort-medium'));
    await tester.ensureVisible(medium);
    await tester.tap(medium);
    await tester.pumpAndSettle();

    await _save(tester);
    expect(out.value?.provider, 'relay');
    expect(out.value?.model, 'glm-5.2');
    expect(out.value?.effort, 'medium');
    expect(out.value?.claudeWorkflow, isTrue);
    expect(out.value?.preferSubtasks, isTrue);
    expect(out.value?.providerSelection, isNull, reason: '固定一条就是手动档');
    expect(out.value?.switchToCli, isNull, reason: '车道没换');
  });

  testWidgets('固定一条：空模型亮出服务端算好的默认，不落到列表第一项', (tester) async {
    // 默认模型由服务端按该线路的历史高频算出（见 native/core/model_default.rs）。
    // 面板必须高亮它；旧会话存的不在候选里的模型（终端 ccswitch 留下的
    // deepseek-flash）一律忽略，退回列表第一项。
    const providers = <Map<String, dynamic>>[
      {
        'id': 'claude-official',
        'name': '官方',
        'protocol': 'anthropic',
        'builtinOfficial': true,
        'isDefaultOfficial': true,
        'modelOptions': ['claude-opus-5', 'claude-sonnet-5'],
      },
    ];

    final computed = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: providers,
        provider: 'claude-official',
        model: '',
        effort: 'medium',
        defaultModel: 'claude-sonnet-5',
      ),
      computed,
    );
    await _save(tester);
    expect(computed.value?.model, 'claude-sonnet-5',
        reason: '服务端算出来的默认就是面板上亮着的那个');

    final stale = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: providers,
        provider: 'claude-official',
        model: '',
        effort: 'medium',
        defaultModel: 'deepseek-flash',
      ),
      stale,
    );
    await _save(tester);
    expect(stale.value?.model, 'claude-opus-5',
        reason: '候选里没有的模型不算默认，退回列表第一项');
  });

  testWidgets('固定一条：裸官方别名落到按账号那条线时仍沿用算好的默认', (tester) async {
    // 登录后线路列表只剩按账号拆开的 id，会话里存的裸 <pool>-official 会被
    // 落到默认那条上；两者仍是同一条线，默认模型不能因此丢掉。
    const providers = <Map<String, dynamic>>[
      {
        'id': 'claude-official-0123456789abcdef',
        'name': '官方',
        'protocol': 'anthropic',
        'builtinOfficial': true,
        'isDefaultOfficial': true,
        'modelOptions': ['claude-opus-5', 'claude-sonnet-5'],
      },
    ];
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: providers,
        provider: 'claude-official',
        model: '',
        effort: 'medium',
        defaultModel: 'claude-sonnet-5',
      ),
      out,
    );
    await _save(tester);
    expect(out.value?.provider, 'claude-official-0123456789abcdef');
    expect(out.value?.model, 'claude-sonnet-5');
  });

  testWidgets('固定一条：换了 CLI 要带回 switchToCli；没线路的车道说自己的账号', (tester) async {
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: _claudeProviders,
        provider: 'relay',
        model: '',
        effort: 'medium',
        cliAvailability: {SessionCli.claude: true, SessionCli.qoder: true},
      ),
      out,
    );

    // qoder 没有 Provider 池：卡片上写「使用 <CLI> 自己的账号」，选它不该出现线路下拉。
    expect(find.byKey(const Key('run-cli-option-qoder')), findsOneWidget);
    await tester.tap(find.byKey(const Key('run-cli-option-qoder')));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('run-providerless-note')), findsOneWidget);
    // 卡片上的理由 + 下面那句说明，说的是同一件事。
    expect(find.text('使用 Qoder CN 自己的账号'), findsNWidgets(2));

    await _save(tester);
    expect(out.value?.provider, '', reason: '没有池子的车道 provider 留空');
    expect(out.value?.switchToCli, 'qoder');
  });

  testWidgets('两段控制：自动挑选 ⇄ 固定一条', (tester) async {
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: _claudeProviders,
        provider: 'relay',
        model: 'glm-5.2',
        effort: 'medium',
      ),
      out,
    );
    expect(find.byKey(const Key('run-cli-option-claude')), findsOneWidget);

    await tester.tap(find.byKey(const Key('run-mode-auto')));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('run-order-order')), findsOneWidget);
    expect(find.byKey(const Key('run-cli-option-claude')), findsNothing);
    // 空池子先给一句提示，而且存不出去。
    expect(find.text('池子还是空的，先添加线路'), findsOneWidget);

    await tester.tap(find.byKey(const Key('run-mode-fixed')));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('run-cli-option-claude')), findsOneWidget);
    expect(find.byKey(const Key('run-order-order')), findsNothing);
    expect(out.value, isNull);
  });

  // ── 自动挑选 ────────────────────────────────────────────────────────────

  const pool = SessionProviderSelection(
    protocol: 'anthropic',
    candidates: [
      SessionProviderCandidate(
        providerId: 'cheap',
        model: 'glm-4.5-flash',
        priority: 1,
        cli: 'claude',
      ),
      SessionProviderCandidate(
        providerId: 'strong',
        model: 'glm-5.2',
        priority: 2,
        cli: 'claude',
      ),
    ],
    maxAttempts: 2,
    sticky: false,
  );

  const poolProviders = <Map<String, dynamic>>[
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

  test('线路池预设持久化挑选策略与档位，但不保存跨信任许可', () async {
    SharedPreferences.setMockInitialValues({});
    final store = RunConfigPresetStore();
    await store.save(
      RunConfigPreset(
        id: 'tiered',
        name: '分级组合',
        protocol: 'anthropic',
        rows: [
          RunPoolRow(lane: 'claude', providerId: 'cheap', markedTier: 1),
          RunPoolRow(
            lane: 'claude',
            providerId: 'strong',
            autoModel: true,
            markedTier: 2,
          ),
        ],
        pickOrder: RunPickOrder.difficulty,
        tiering: RunTiering.manual,
        maxAttempts: 2,
        sticky: false,
        savedAt: 1,
      ),
    );
    final restored = (await store.load()).single;
    expect(restored.pickOrder, RunPickOrder.difficulty);
    expect(restored.tiering, RunTiering.manual);
    expect(restored.rows[1].markedTier, 2);
    expect(restored.rows[1].autoModel, isTrue);
    expect(restored.sticky, isFalse);
    final raw = (await SharedPreferences.getInstance()).getString(
      runConfigPresetKey,
    )!;
    expect(raw, isNot(contains('allowCrossTrust')));
    expect(raw, isNot(contains('apiKey')));
  });

  test('预设存子任务线路与模型（不含密钥），老预设读出来是「跟随主线路」', () async {
    SharedPreferences.setMockInitialValues({});
    final store = RunConfigPresetStore();
    await store.save(
      RunConfigPreset(
        id: 'with-sub',
        name: '带子任务',
        protocol: 'anthropic',
        rows: [
          RunPoolRow(lane: 'claude', providerId: 'cheap'),
          RunPoolRow(lane: 'claude', providerId: 'strong'),
        ],
        pickOrder: RunPickOrder.order,
        tiering: RunTiering.jev,
        maxAttempts: 2,
        sticky: true,
        savedAt: 1,
        subagentProviderId: 'strong',
        subagentModel: 'glm-5.2',
      ),
    );
    final raw = (await SharedPreferences.getInstance()).getString(
      runConfigPresetKey,
    )!;
    expect(raw, contains('"subagent"'));
    expect(raw, contains('glm-5.2'));
    expect(raw, isNot(contains('apiKey')));
    final restored = (await store.load()).single;
    expect(restored.subagentProviderId, 'strong');
    expect(restored.subagentModel, 'glm-5.2');

    // 老预设（本 App 早先与 web 早先写的）没有 subagent 这一段。
    SharedPreferences.setMockInitialValues({
      runConfigPresetKey: jsonEncode([
        {
          'id': 'legacy',
          'name': '老预设',
          'protocol': 'anthropic',
          'pick': 'order',
          'tiering': 'price',
          'maxAttempts': 2,
          'sticky': true,
          'savedAt': 1,
          'candidates': [
            {'providerId': 'cheap', 'cli': 'claude', 'model': null, 'priority': 1},
            {
              'providerId': 'strong',
              'cli': 'claude',
              'model': null,
              'priority': 2,
            },
          ],
        },
      ]),
    });
    final legacy = (await RunConfigPresetStore().load()).single;
    expect(legacy.subagentProviderId, '');
    expect(legacy.subagentModel, '');
  });

  testWidgets('按顺序的池子：行、模型下拉、更多里的策略，保存原样写回', (tester) async {
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: 'glm-4.5-flash',
        effort: 'medium',
        providerSelection: pool,
      ),
      out,
    );

    // 老池子直接开在自动挑选那一段上。
    expect(find.byKey(const Key('run-pool-row-claude:cheap')), findsOneWidget);
    expect(find.byKey(const Key('run-pool-row-claude:strong')), findsOneWidget);
    expect(find.text('便宜线'), findsOneWidget);
    expect(find.text('主力线'), findsOneWidget);
    expect(
      find.byKey(const Key('run-pool-model-claude:strong')),
      findsOneWidget,
    );
    final effort = find.byKey(const Key('run-pool-effort-claude:strong'));
    await tester.ensureVisible(effort);
    await tester.tap(effort);
    await tester.pumpAndSettle();
    await tester.tap(find.text('超高').last);
    await tester.pumpAndSettle();
    final workflow = find.descendant(of: find.byKey(const Key('run-pool-row-claude:strong')), matching: find.text('Claude 动态工作流'));
    await tester.ensureVisible(workflow);
    await tester.tap(workflow);
    await tester.pumpAndSettle();
    // 按顺序没有档位可选（那是按难度才有的东西）。
    expect(find.byKey(const Key('run-pool-tier-claude:cheap-1')), findsNothing);

    // 「▸ 更多」里才放策略开关。
    expect(find.byKey(const Key('run-sticky')), findsNothing);
    await tester.ensureVisible(find.byKey(const Key('run-auto-more-toggle')));
    await tester.tap(find.byKey(const Key('run-auto-more-toggle')));
    await tester.pumpAndSettle();
    expect(
      tester.widget<SwitchListTile>(find.byKey(const Key('run-sticky'))).value,
      isFalse,
      reason: '池子里的 sticky=false 要回显',
    );
    expect(find.byKey(const Key('run-max-attempts-2')), findsOneWidget);

    await _save(tester);
    final saved = out.value?.providerSelection;
    expect(saved?.cliSwitch, 'failover');
    expect(saved?.routing, isNull);
    expect(saved?.sticky, isFalse);
    expect(saved?.candidates, hasLength(2));
    expect(saved?.candidates.map((c) => c.cli), ['claude', 'claude']);
    expect(saved?.candidates.first.model, 'glm-4.5-flash');
    expect(saved?.candidates.last.effort, 'xhigh');
    expect(saved?.candidates.last.claudeWorkflow, isTrue);
    expect(saved?.candidates.first.claudeWorkflow, isFalse);
    // 面板交回的第一条就是这一轮真跑的那条。
    expect(out.value?.provider, 'cheap');
    expect(out.value?.model, 'glm-4.5-flash');
  });

  // ── 额度（limit）在自动挑选里的呈现 ──────────────────────────────────────

  testWidgets('自动池的行给有额度的线路加小字副行；没额度的行保持原样', (tester) async {
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: [
          {
            'id': 'cheap',
            'name': '便宜线',
            'protocol': 'anthropic',
            'modelOptions': ['glm-4.5-flash'],
            'limit': {
              'bar': {'text': '5h 87%'},
            },
          },
          {
            'id': 'strong',
            'name': '主力线',
            'protocol': 'anthropic',
            'modelOptions': ['glm-5.2'],
          },
        ],
        provider: 'cheap',
        model: 'glm-4.5-flash',
        effort: 'medium',
        providerSelection: pool,
      ),
      out,
    );

    final cheapRow = find.byKey(const Key('run-pool-row-claude:cheap'));
    final strongRow = find.byKey(const Key('run-pool-row-claude:strong'));
    expect(
      find.descendant(of: cheapRow, matching: find.text('5h 87%')),
      findsOneWidget,
    );
    // limit 为 null 的行不建副行：既没有额度文案，也不会因此变高。
    expect(
      find.descendant(of: strongRow, matching: find.textContaining('%')),
      findsNothing,
    );
  });

  testWidgets('添加线路列表：有额度的线路带小字副标题，没额度的行没有副标题', (tester) async {
    final s = await settings(host: 'http://server.example');
    final client = MockClient((request) async {
      if (request.url.path == '/api/providers') {
        return _json(200, {
          'providers': [
            {
              'id': 'exp-with-limit',
              'name': '有额度线路',
              'protocol': 'anthropic',
              'limit': {
                'bar': {'text': '1wk 42%'},
              },
            },
            {
              'id': 'exp-no-limit',
              'name': '无额度线路',
              'protocol': 'anthropic',
            },
          ],
        });
      }
      return _json(200, {'ok': true, 'models': const []});
    });
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: '',
        effort: 'medium',
        providerSelection: pool,
        settings: s,
        httpClient: client,
        cliAvailability: const {SessionCli.claude: true},
      ),
      out,
    );

    await tester.ensureVisible(find.byKey(const Key('run-add-line')));
    await tester.tap(find.byKey(const Key('run-add-line')));
    await tester.pumpAndSettle();

    final withLimit = find.byKey(
      const Key('run-add-line-claude-exp-with-limit'),
    );
    final noLimit = find.byKey(
      const Key('run-add-line-claude-exp-no-limit'),
    );
    expect(withLimit, findsOneWidget);
    expect(noLimit, findsOneWidget);
    expect(
      find.descendant(of: withLimit, matching: find.text('1wk 42%')),
      findsOneWidget,
    );
    expect(
      find.descendant(of: noLimit, matching: find.textContaining('%')),
      findsNothing,
    );
    expect(tester.widget<ListTile>(noLimit).subtitle, isNull);
  });

  // ── 混池 + 子任务 ───────────────────────────────────────────────────────

  const mixedProviders = <Map<String, dynamic>>[
    {
      'id': 'official-line',
      'name': '官方',
      'protocol': 'anthropic',
      'isOfficial': true,
      'modelOptions': ['claude-opus-5'],
    },
    {
      'id': 'my-line',
      'name': '自建',
      'protocol': 'anthropic',
      'modelOptions': ['glm-5.2'],
    },
  ];

  const mixedPool = SessionProviderSelection(
    protocol: 'anthropic',
    candidates: [
      SessionProviderCandidate(
        providerId: 'official-line',
        priority: 1,
        cli: 'claude',
      ),
      SessionProviderCandidate(providerId: 'my-line', priority: 2, cli: 'claude'),
    ],
    maxAttempts: 2,
    sticky: true,
  );

  testWidgets('官方与自管的混池默认放行：没有跨信任开关，wire 上带 allowCrossTrust', (
    tester,
  ) async {
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: mixedProviders,
        provider: 'my-line',
        model: '',
        effort: 'medium',
        providerSelection: mixedPool,
      ),
      out,
    );

    // 面板上不该再有这门开关（连「更多」里也没有）。
    expect(find.byKey(const Key('run-cross-trust')), findsNothing);
    expect(find.textContaining('跨信任'), findsNothing);
    await tester.ensureVisible(find.byKey(const Key('run-auto-more-toggle')));
    await tester.tap(find.byKey(const Key('run-auto-more-toggle')));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('run-cross-trust')), findsNothing);

    await _save(tester);
    expect(out.value?.providerSelection?.allowCrossTrust, isTrue);
    expect(tester.takeException(), isNull);
  });

  testWidgets('只有自管线路的池子不标 allowCrossTrust', (tester) async {
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: '',
        effort: 'medium',
        providerSelection: pool,
      ),
      out,
    );
    await _save(tester);
    expect(out.value?.providerSelection?.allowCrossTrust, isFalse);
  });

  testWidgets('自动挑选：子任务线路与模型和固定一条同一项设置，一起交回去', (
    tester,
  ) async {
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: '',
        effort: 'medium',
        providerSelection: pool,
      ),
      out,
    );

    // 子任务常驻在面板上，不再折在「高级」里 —— 和固定一条是同一条设置。
    expect(find.byKey(const ValueKey('run-subagent-section')), findsOneWidget);
    expect(find.byKey(const ValueKey('run-advanced-toggle')), findsNothing);
    await tester.ensureVisible(find.byKey(const Key('run-subagent-provider')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('run-subagent-provider')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('主力线').last);
    await tester.pumpAndSettle();
    await tester.ensureVisible(find.byKey(const Key('run-subagent-model')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('run-subagent-model')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('glm-5.2').last);
    await tester.pumpAndSettle();

    await _save(tester);
    expect(out.value?.subagent?.providerId, 'strong');
    expect(out.value?.subagent?.model, 'glm-5.2');
    expect(tester.takeException(), isNull);
  });

  testWidgets('自动挑选：主车道不支持子任务时，「高级：子任务」整块不出现', (tester) async {
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: [],
        provider: '',
        model: '',
        effort: 'medium',
        // 池子排第一的那行是 grok —— 它不在子任务 CLI 表里（只有 claude / codex 两家）。
        providerSelection: SessionProviderSelection(
          protocol: 'anthropic',
          candidates: [
            SessionProviderCandidate(
              providerId: 'grok-line',
              priority: 1,
              cli: 'grok',
            ),
            SessionProviderCandidate(
              providerId: 'other-line',
              priority: 2,
              cli: 'grok',
            ),
          ],
          maxAttempts: 2,
          sticky: true,
        ),
      ),
      out,
    );

    expect(
      find.byKey(const Key('run-pool-row-grok:grok-line')),
      findsOneWidget,
    );
    expect(find.byKey(const ValueKey('run-advanced-toggle')), findsNothing);
    expect(find.byKey(const Key('run-subagent-provider')), findsNothing);
    expect(tester.takeException(), isNull);
  });

  testWidgets('按难度：Jev 就绪状态 + 档位来源，两档都写得出', (tester) async {
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: 'glm-4.5-flash',
        effort: 'medium',
        providerSelection: pool,
      ),
      out,
    );

    await tester.tap(find.byKey(const Key('run-order-difficulty')));
    await tester.pumpAndSettle();
    // 池子里没有 routing 块 = 还没配过 Jev。
    expect(find.byKey(const Key('run-jev-status')), findsOneWidget);
    expect(find.textContaining('先配置 Jev'), findsOneWidget);
    // 默认「交给 Jev」：档位由价格表算，面板上不标。
    expect(find.byKey(const Key('run-tiering-jev')), findsOneWidget);
    expect(find.byKey(const Key('run-pool-tier-claude:cheap-1')), findsNothing);

    await tester.tap(find.byKey(const Key('run-tiering-manual')));
    await tester.pumpAndSettle();
    expect(
      find.byKey(const Key('run-pool-tier-claude:cheap-1')),
      findsOneWidget,
    );
    expect(
      find.byKey(const Key('run-pool-tier-claude:strong-3')),
      findsOneWidget,
    );
    // 手点一下「便宜线 = 简单」：没点的那条按模型名猜（主力线归复杂）。
    await tester.ensureVisible(
      find.byKey(const Key('run-pool-tier-claude:cheap-1')),
    );
    await tester.tap(find.byKey(const Key('run-pool-tier-claude:cheap-1')));
    await tester.pumpAndSettle();

    await _save(tester);
    final routing = out.value?.providerSelection?.routing;
    expect(routing?.provider, 'jev');
    expect(routing?.tiers, ['t1', 't2']);
    expect(out.value?.providerSelection?.cliSwitch, 'routing');
    expect(out.value?.providerSelection?.candidates.map((c) => c.tier), [
      't1',
      't2',
    ]);
  });

  testWidgets('交给 Jev：写价格档，候选不带 tier，面板不暴露的旋钮原样带回', (tester) async {
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: 'glm-4.5-flash',
        effort: 'medium',
        providerSelection: const SessionProviderSelection(
          protocol: 'anthropic',
          candidates: [
            SessionProviderCandidate(
              providerId: 'cheap',
              model: 'glm-4.5-flash',
              priority: 1,
              cli: 'claude',
            ),
            SessionProviderCandidate(
              providerId: 'strong',
              model: 'glm-5.2',
              priority: 2,
              cli: 'claude',
            ),
          ],
          maxAttempts: 2,
          routing: SessionProviderRouting(
            apiKeyName: 'my-key',
            model: 'typesafe-ai/jev',
            timeoutMs: 4000,
          ),
        ),
      ),
      out,
    );

    // 池子里带着 routing 块 = 配过 Jev 了。
    expect(
      find.byKey(const Key('run-order-difficulty')),
      findsOneWidget,
      reason: 'routing 在 = 按难度',
    );
    expect(find.textContaining('Jev（判断消息难度的小模型）已就绪'), findsOneWidget);

    await _save(tester);
    final saved = out.value?.providerSelection;
    expect(saved?.routing?.tiering, 'price');
    expect(saved?.routing?.tiers, isEmpty);
    expect(saved?.routing?.apiKeyName, 'my-key');
    expect(saved?.routing?.model, 'typesafe-ai/jev');
    expect(saved?.routing?.timeoutMs, 4000);
    expect(saved?.candidates.map((c) => c.tier), [null, null]);
  });

  // ── 车道规则 ────────────────────────────────────────────────────────────

  testWidgets('行首车道菜单：跑不了的车道灰着并说明理由', (tester) async {
    final out = _Captured();
    // relay 是 responses 协议：挂不到 claude 车道上（那是面板给不了的组合）。
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: [
          {
            'id': 'relay',
            'name': 'Responses 中继',
            'protocol': 'openai_responses',
          },
          {'id': 'strong', 'name': '主力线', 'protocol': 'openai_responses'},
        ],
        provider: 'relay',
        model: '',
        effort: 'medium',
        cliAvailability: {SessionCli.claude: true, SessionCli.codex: true},
        providerSelection: SessionProviderSelection(
          protocol: 'openai_responses',
          candidates: [
            SessionProviderCandidate(
              providerId: 'relay',
              priority: 1,
              cli: 'claude',
            ),
            SessionProviderCandidate(
              providerId: 'strong',
              priority: 2,
              cli: 'claude',
            ),
          ],
          maxAttempts: 2,
        ),
      ),
      out,
    );

    await tester.tap(find.byKey(const Key('run-pool-lane-claude:relay')));
    await tester.pumpAndSettle();
    // claude 是 anthropic 车道，跑不了 responses 线路；zcode / kimi 还要 baseUrl。
    expect(find.text('协议不兼容'), findsWidgets);
    expect(find.text('需要 baseUrl + token'), findsWidgets);

    // 换成 codex（responses 车道，菜单里排最前的那条）就合法了 —— 行 id 跟着车道走。
    await tester.tap(find.text('Codex').first);
    await tester.pumpAndSettle();
    expect(
      find.byKey(const Key('run-pool-row-codex:relay')),
      findsOneWidget,
    );

    await _save(tester);
    expect(out.value?.providerSelection?.candidates.first.cli, 'codex');
    expect(out.value?.switchToCli, 'codex', reason: '池子第一条换了车道');
  });

  testWidgets('遗留的无效行：黄标 + 原因，但不进候选也不算有效行', (tester) async {
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: 'glm-4.5-flash',
        effort: 'medium',
        // OpenCode 原生线路只能跑在 opencode 车道上 —— 这条是坏的，留着给用户改。
        providerSelection: SessionProviderSelection(
          protocol: 'anthropic',
          candidates: [
            SessionProviderCandidate(
              providerId: 'cheap',
              priority: 1,
              cli: 'claude',
            ),
            SessionProviderCandidate(
              providerId: 'strong',
              priority: 2,
              cli: 'claude',
            ),
            SessionProviderCandidate(
              providerId: 'opencode-native:opencodego',
              priority: 3,
              cli: 'claude',
            ),
          ],
          maxAttempts: 2,
        ),
      ),
      out,
    );

    final bad = find.byKey(
      const Key('run-pool-row-claude:opencode-native:opencodego'),
    );
    expect(bad, findsOneWidget, reason: '坏行留在面板上，不能被静默丢掉');
    expect(
      find.byKey(
        const Key('run-pool-row-problem-claude:opencode-native:opencodego'),
      ),
      findsOneWidget,
    );
    expect(
      find.textContaining('OpenCode 原生线路只能跑在 OpenCode 车道上'),
      findsOneWidget,
    );

    // 另外两条有效 → 仍能存，只是坏行不上 wire。
    await _save(tester);
    expect(out.value?.providerSelection?.candidates, hasLength(2));
    expect(out.value?.providerSelection?.candidates.map((c) => c.providerId), [
      'cheap',
      'strong',
    ]);
  });

  testWidgets('添加线路：只列能用到的组合，OpenCode 那一组只列它自己的原生线路', (tester) async {
    final s = await settings(host: 'http://server.example');
    final client = MockClient((request) async {
      final cli = request.url.queryParameters['cli'] ?? '';
      if (request.url.path == '/api/opencode/models') {
        return _json(200, {
          'models': [
            {'provider': 'opencodego', 'model': 'kimi-k2', 'label': 'K2'},
          ],
        });
      }
      if (request.url.path == '/api/codex/models') {
        return _json(200, {'ok': true, 'models': const []});
      }
      if (request.url.path == '/api/providers') {
        if (cli == 'opencode') {
          return _json(200, {
            'providers': [
              {'id': 'oc-managed', 'name': 'OC 中继', 'protocol': 'anthropic'},
            ],
          });
        }
        return _json(200, {
          'providers': [
            {'id': '$cli-line', 'name': '$cli 线路', 'protocol': 'anthropic'},
          ],
        });
      }
      return _json(404, {'error': 'not found'});
    });

    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: 'glm-4.5-flash',
        effort: 'medium',
        settings: s,
        httpClient: client,
        cliAvailability: {
          SessionCli.claude: true,
          SessionCli.codex: true,
          SessionCli.opencode: true,
        },
        providerSelection: const SessionProviderSelection(
          protocol: 'anthropic',
          candidates: [
            SessionProviderCandidate(
              providerId: 'cheap',
              priority: 1,
              cli: 'claude',
            ),
            SessionProviderCandidate(
              providerId: 'opencode-native:opencodego',
              priority: 2,
              cli: 'opencode',
            ),
          ],
          maxAttempts: 2,
        ),
      ),
      out,
    );

    await tester.ensureVisible(find.byKey(const Key('run-add-line')));
    await tester.tap(find.byKey(const Key('run-add-line')));
    await tester.pumpAndSettle();

    expect(find.byKey(const Key('run-add-line-search')), findsOneWidget);
    // OpenCode 组里只有它自己的原生线路（中继那一条要回上面的 claude 组找）。
    expect(
      find.byKey(const Key('run-add-line-opencode-opencode-native:opencodego')),
      findsOneWidget,
    );
    expect(
      find.byKey(const Key('run-add-line-opencode-oc-managed')),
      findsNothing,
    );
    expect(find.textContaining('上面的线路也都能跑'), findsOneWidget);
    // 已经在池子里的那条挂着 ✓，点不动。
    expect(find.text('✓ 已在池里'), findsOneWidget);
    expect(
      tester
          .widget<ListTile>(
            find.byKey(
              const Key('run-add-line-opencode-opencode-native:opencodego'),
            ),
          )
          .onTap,
      isNull,
    );

    // 搜索能过滤，点一条就把行加进池子。
    await tester.enterText(find.byKey(const Key('run-add-line-search')), '线路');
    await tester.pumpAndSettle();
    await tester.tap(
      find.byKey(const Key('run-add-line-codex-codex-line')),
    );
    await tester.pumpAndSettle();
    expect(
      find.byKey(const Key('run-pool-row-codex:codex-line')),
      findsOneWidget,
    );
  });

  testWidgets('添加线路：整批取不到时说加载失败并给重试，不是「没有可用线路」', (tester) async {
    final s = await settings(host: 'http://server.example');
    var calls = 0;
    final client = MockClient((request) async {
      if (request.url.path == '/api/opencode/models') {
        return _json(200, {'models': const []});
      }
      calls += 1;
      return _json(500, {'error': 'boom'});
    });

    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: '',
        effort: 'medium',
        settings: s,
        httpClient: client,
        cliAvailability: {SessionCli.claude: true, SessionCli.codex: true},
        providerSelection: pool,
      ),
      out,
    );
    await tester.ensureVisible(find.byKey(const Key('run-add-line')));
    await tester.tap(find.byKey(const Key('run-add-line')));
    await tester.pumpAndSettle();

    expect(find.text('线路列表加载失败'), findsOneWidget);
    expect(find.text('没有可用线路'), findsNothing);
    final before = calls;
    await tester.tap(find.byKey(const Key('run-add-line-retry')));
    await tester.pumpAndSettle();
    expect(calls, greaterThan(before), reason: '重试要真的再打一次');
  });

  testWidgets('添加线路：长清单在刘海屏内滚动，搜索框留在上方', (tester) async {
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1;
    tester.view.padding = const FakeViewPadding(top: 47, bottom: 34);
    addTearDown(tester.view.reset);
    final s = await settings(host: 'http://server.example');
    final client = MockClient((request) async {
      if (request.url.path == '/api/providers') {
        return _json(200, {
          'providers': [
            for (var i = 0; i < 32; i++)
              {'id': 'line-$i', 'name': '线路 $i', 'protocol': 'anthropic'},
          ],
        });
      }
      return _json(200, {'ok': true});
    });
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claudeExp,
        providers: poolProviders,
        provider: 'cheap',
        model: '',
        effort: 'medium',
        settings: s,
        httpClient: client,
        cliAvailability: const {SessionCli.claudeExp: true},
        providerSelection: pool,
      ),
      out,
    );
    await tester.ensureVisible(find.byKey(const Key('run-add-line')));
    await tester.tap(find.byKey(const Key('run-add-line')));
    await tester.pumpAndSettle();

    final list = find.byKey(const Key('run-add-line-list'));
    final search = find.byKey(const Key('run-add-line-search'));
    final scrollable = find.descendant(
      of: list,
      matching: find.byType(Scrollable),
    );
    final position = tester.state<ScrollableState>(scrollable).position;
    expect(position.maxScrollExtent, greaterThan(0));
    expect(
      tester.getTopLeft(find.text('添加线路').last).dy,
      greaterThanOrEqualTo(47),
    );
    final searchTop = tester.getTopLeft(search).dy;
    await tester.drag(list, const Offset(0, -600));
    await tester.pumpAndSettle();
    expect(position.pixels, greaterThan(0));
    expect(tester.getTopLeft(search).dy, searchTop);
    await tester.scrollUntilVisible(
      find.byKey(const Key('run-add-line-claude-line-31')),
      350,
      scrollable: scrollable,
    );
    final last = find.byKey(const Key('run-add-line-claude-line-31'));
    expect(last.hitTestable(), findsOneWidget);
    await tester.tap(last);
    await tester.pumpAndSettle();
    expect(
      find.byKey(const Key('run-pool-row-claude:line-31')),
      findsOneWidget,
    );
    expect(tester.takeException(), isNull);
  });

  testWidgets('线路池预设：存草稿、取消套用、确认套用，再由底部保存生效', (tester) async {
    final s = await settings(host: 'http://server.example');
    final client = MockClient((request) async {
      if (request.url.path == '/api/providers') {
        return _json(200, {'providers': poolProviders});
      }
      return _json(200, {'ok': true});
    });
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: '',
        effort: 'medium',
        providerSelection: pool,
        settings: s,
        httpClient: client,
        cliAvailability: const {SessionCli.claude: true},
      ),
      out,
    );

    await tester.tap(find.byKey(const Key('run-preset-save')));
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const Key('run-preset-name')), '日常双线路');
    await tester.tap(find.byKey(const Key('run-preset-name-save')));
    await tester.pumpAndSettle();
    expect(out.value, isNull, reason: '存预设不等于保存会话');
    final raw = (await SharedPreferences.getInstance()).getString(
      runConfigPresetKey,
    )!;
    expect(raw, contains('日常双线路'));
    expect(raw, isNot(contains('allowCrossTrust')));
    expect(raw, isNot(contains('apiKey')));

    final cheap = find.byKey(const Key('run-pool-row-claude:cheap'));
    final strong = find.byKey(const Key('run-pool-row-claude:strong'));
    await tester.ensureVisible(cheap);
    await tester.tap(
      find.descendant(of: cheap, matching: find.byTooltip('下移')),
    );
    await tester.pumpAndSettle();
    expect(tester.getTopLeft(strong).dy, lessThan(tester.getTopLeft(cheap).dy));

    Future<void> choose() async {
      await tester.ensureVisible(find.byKey(const Key('run-preset-choose')));
      await tester.tap(find.byKey(const Key('run-preset-choose')));
      await tester.pumpAndSettle();
      await tester.tap(find.text('日常双线路'));
      await tester.pumpAndSettle();
    }

    await choose();
    await tester.tap(
      find.descendant(of: find.byType(AlertDialog), matching: find.text('取消')),
    );
    await tester.pumpAndSettle();
    expect(tester.getTopLeft(strong).dy, lessThan(tester.getTopLeft(cheap).dy));

    await choose();
    await tester.tap(find.text('套用').last);
    await tester.pumpAndSettle();
    expect(tester.getTopLeft(cheap).dy, lessThan(tester.getTopLeft(strong).dy));
    expect(out.value, isNull);
    await _save(tester);
    expect(out.value?.providerSelection?.candidates.first.providerId, 'cheap');
    expect(tester.takeException(), isNull);
  });

  testWidgets('会话池子来自预设：打开面板就写出预设名，原样保存不丢出处', (tester) async {
    final s = await settings(host: 'http://server.example');
    await RunConfigPresetStore().save(
      RunConfigPreset(
        id: 'p-daily',
        name: '日常双线路',
        protocol: 'anthropic',
        rows: [
          RunPoolRow(lane: 'claude', providerId: 'cheap', model: 'glm-4.5-flash'),
          RunPoolRow(lane: 'claude', providerId: 'strong', model: 'glm-5.2'),
        ],
        pickOrder: RunPickOrder.order,
        tiering: RunTiering.jev,
        maxAttempts: 2,
        sticky: false,
        savedAt: 1,
      ),
    );
    final client = MockClient((request) async {
      if (request.url.path == '/api/providers') {
        return _json(200, {'providers': poolProviders});
      }
      return _json(500, {});
    });
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: '',
        effort: 'medium',
        providerSelection: pool.withPreset('p-daily'),
        settings: s,
        httpClient: client,
        cliAvailability: const {SessionCli.claude: true},
      ),
      out,
    );

    expect(find.text('当前预设：日常双线路'), findsOneWidget);
    expect(
      find.text('更新预设'),
      findsOneWidget,
      reason: '认出来的预设就是正在套用的那份，可以直接原地更新',
    );
    await _save(tester);
    expect(out.value?.providerSelection?.presetId, 'p-daily');
    expect(
      out.value?.providerLabel,
      startsWith('Auto · 日常双线路 → '),
      reason: '保存提示也说出套的是哪份预设',
    );
    expect(tester.takeException(), isNull);
  });

  testWidgets('老池子没有 presetId：按线路池认出预设，保存时补上出处', (tester) async {
    final s = await settings(host: 'http://server.example');
    await RunConfigPresetStore().save(
      RunConfigPreset(
        id: 'p-daily',
        name: '日常双线路',
        protocol: 'anthropic',
        rows: [
          RunPoolRow(lane: 'claude', providerId: 'cheap', model: 'glm-4.5-flash'),
          RunPoolRow(lane: 'claude', providerId: 'strong', model: 'glm-5.2'),
        ],
        pickOrder: RunPickOrder.order,
        tiering: RunTiering.jev,
        maxAttempts: 2,
        sticky: false,
        savedAt: 1,
      ),
    );
    final client = MockClient((request) async {
      if (request.url.path == '/api/providers') {
        return _json(200, {'providers': poolProviders});
      }
      return _json(500, {});
    });
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: '',
        effort: 'medium',
        providerSelection: pool,
        settings: s,
        httpClient: client,
        cliAvailability: const {SessionCli.claude: true},
      ),
      out,
    );

    expect(find.text('当前预设：日常双线路'), findsOneWidget);
    await _save(tester);
    expect(out.value?.providerSelection?.presetId, 'p-daily');
    expect(tester.takeException(), isNull);
  });

  testWidgets('手搭的池子认不出预设：不显示预设名，也不凭空写出处', (tester) async {
    final s = await settings(host: 'http://server.example');
    final client = MockClient((request) async {
      if (request.url.path == '/api/providers') {
        return _json(200, {'providers': poolProviders});
      }
      return _json(500, {});
    });
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: '',
        effort: 'medium',
        providerSelection: pool,
        settings: s,
        httpClient: client,
        cliAvailability: const {SessionCli.claude: true},
      ),
      out,
    );

    expect(find.byKey(const Key('run-preset-active')), findsNothing);
    expect(find.text('更新预设'), findsNothing);
    await _save(tester);
    expect(out.value?.providerSelection, isNotNull);
    expect(out.value?.providerSelection?.presetId, isNull);
    expect(tester.takeException(), isNull);
  });

  testWidgets('套用后的预设可以原地更新，不用再输名字', (tester) async {
    final s = await settings(host: 'http://server.example');
    final client = MockClient((request) async {
      if (request.url.path == '/api/providers') {
        return _json(200, {'providers': poolProviders});
      }
      return _json(200, {'ok': true});
    });
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: '',
        effort: 'medium',
        providerSelection: pool,
        settings: s,
        httpClient: client,
        cliAvailability: const {SessionCli.claude: true},
      ),
      out,
    );

    await tester.tap(find.byKey(const Key('run-preset-save')));
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const Key('run-preset-name')), '日常双线路');
    await tester.tap(find.byKey(const Key('run-preset-name-save')));
    await tester.pumpAndSettle();
    expect(
      find.text('更新预设'),
      findsOneWidget,
      reason: '刚存的这份就是当前预设，改完可以直接更新',
    );

    await tester.ensureVisible(find.byKey(const Key('run-preset-choose')));
    await tester.tap(find.byKey(const Key('run-preset-choose')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('日常双线路'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('套用').last);
    await tester.pumpAndSettle();
    expect(
      find.text('更新预设'),
      findsOneWidget,
      reason: '套用后按钮变成更新，而不是再存一份',
    );

    final cheap = find.byKey(const Key('run-pool-row-claude:cheap'));
    await tester.ensureVisible(cheap);
    await tester.tap(
      find.descendant(of: cheap, matching: find.byTooltip('下移')),
    );
    await tester.pumpAndSettle();

    await tester.ensureVisible(find.byKey(const Key('run-preset-update')));
    await tester.tap(find.byKey(const Key('run-preset-update')));
    await tester.pumpAndSettle();
    expect(find.text('更新预设？'), findsOneWidget, reason: '更新前要确认');
    await tester.tap(find.text('更新').last);
    await tester.pumpAndSettle();

    final raw = (await SharedPreferences.getInstance()).getString(
      runConfigPresetKey,
    )!;
    final list = jsonDecode(raw) as List;
    expect(list.length, 1, reason: '原地更新，不新增第二份预设');
    expect(list.first['name'], '日常双线路');
    expect(
      (list.first['candidates'] as List)
          .map((item) => item['providerId'])
          .toList(),
      ['strong', 'cheap'],
    );
    expect(find.text('更新预设'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('预设带上子任务：存下来再套用，子任务线路与模型回到面板', (tester) async {
    final s = await settings(host: 'http://server.example');
    final client = MockClient((request) async {
      if (request.url.path == '/api/providers') {
        return _json(200, {'providers': poolProviders});
      }
      return _json(200, {'ok': true});
    });
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: '',
        effort: 'medium',
        providerSelection: pool,
        settings: s,
        httpClient: client,
        cliAvailability: const {SessionCli.claude: true},
      ),
      out,
    );

    // 先挂一条子任务线路 + 模型（子任务常驻，不用先展开「高级」）。
    await tester.ensureVisible(find.byKey(const Key('run-subagent-provider')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('run-subagent-provider')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('主力线').last);
    await tester.pumpAndSettle();
    await tester.ensureVisible(find.byKey(const Key('run-subagent-model')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('run-subagent-model')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('glm-5.2').last);
    await tester.pumpAndSettle();

    await tester.ensureVisible(find.byKey(const Key('run-preset-save')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('run-preset-save')));
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const Key('run-preset-name')), '带子任务');
    await tester.tap(find.byKey(const Key('run-preset-name-save')));
    await tester.pumpAndSettle();
    final raw = (await SharedPreferences.getInstance()).getString(
      runConfigPresetKey,
    )!;
    expect(raw, contains('"subagent"'));
    expect(raw, contains('"providerId":"strong"'));

    // 把子任务改回「随主」，再套用预设 —— 设置要跟着回来。
    await tester.ensureVisible(find.byKey(const Key('run-subagent-provider')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('run-subagent-provider')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('随主').last);
    await tester.pumpAndSettle();
    expect(
      find.descendant(
        of: find.byKey(const Key('run-subagent-provider')),
        matching: find.text('主力线'),
      ),
      findsNothing,
    );

    await tester.ensureVisible(find.byKey(const Key('run-preset-choose')));
    await tester.tap(find.byKey(const Key('run-preset-choose')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('带子任务'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('套用').last);
    await tester.pumpAndSettle();
    // 预设里的子任务线路回到面板上（下拉按钮里显示的是它的名字）。
    expect(
      find.descendant(
        of: find.byKey(const Key('run-subagent-provider')),
        matching: find.text('主力线'),
      ),
      findsOneWidget,
    );

    await _save(tester);
    expect(out.value?.subagent?.providerId, 'strong');
    expect(out.value?.subagent?.model, 'glm-5.2');
    expect(tester.takeException(), isNull);
  });

  testWidgets('预设中的线路消失时不覆盖草稿；删除预设也不改当前池', (tester) async {
    final s = await settings(host: 'http://server.example');
    await RunConfigPresetStore().save(
      RunConfigPreset(
        id: 'stale',
        name: '旧组合',
        protocol: 'anthropic',
        rows: [
          RunPoolRow(lane: 'claude', providerId: 'cheap'),
          RunPoolRow(lane: 'claude', providerId: 'deleted-line'),
        ],
        pickOrder: RunPickOrder.order,
        tiering: RunTiering.jev,
        maxAttempts: 2,
        sticky: true,
        savedAt: 1,
      ),
    );
    final client = MockClient(
      (request) async => _json(200, {'providers': poolProviders}),
    );
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: '',
        effort: 'medium',
        providerSelection: pool,
        settings: s,
        httpClient: client,
        cliAvailability: const {SessionCli.claude: true},
      ),
      out,
    );

    await tester.tap(find.byKey(const Key('run-preset-choose')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('旧组合'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('套用').last);
    await tester.pumpAndSettle();
    // 失效线路按「id 前 8 位 + 车道」列出来，而不是只说一个裸 id。
    expect(
      find.textContaining('预设中的这些线路已不可用：deleted-（claude）'),
      findsOneWidget,
    );
    expect(find.textContaining('未套用'), findsOneWidget);
    expect(find.byKey(const Key('run-pool-row-claude:strong')), findsOneWidget);
    expect(
      find.byKey(const Key('run-pool-row-claude:deleted-line')),
      findsNothing,
    );

    await tester.tap(find.byKey(const Key('run-preset-choose')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('run-preset-delete-stale')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('删除').last);
    await tester.pumpAndSettle();
    expect(await RunConfigPresetStore().load(), isEmpty);
    expect(find.byKey(const Key('run-pool-row-claude:strong')), findsOneWidget);
    expect(out.value, isNull);
    expect(tester.takeException(), isNull);
  });

  testWidgets('预设列表：含已删除线路的预设标出条数并用警示色', (tester) async {
    final s = await settings(host: 'http://server.example');
    await RunConfigPresetStore().save(
      RunConfigPreset(
        id: 'stale-mark',
        name: '丢了一条',
        protocol: 'anthropic',
        rows: [
          RunPoolRow(lane: 'claude', providerId: 'cheap'),
          RunPoolRow(lane: 'claude', providerId: 'deleted-line'),
        ],
        pickOrder: RunPickOrder.order,
        tiering: RunTiering.jev,
        maxAttempts: 2,
        sticky: true,
        savedAt: 1,
      ),
    );
    final client = MockClient(
      (request) async => _json(200, {'providers': poolProviders}),
    );
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: '',
        effort: 'medium',
        providerSelection: pool,
        settings: s,
        httpClient: client,
        cliAvailability: const {SessionCli.claude: true},
      ),
      out,
    );

    await tester.tap(find.byKey(const Key('run-preset-choose')));
    await tester.pumpAndSettle();
    final subtitle = find.text('2 条线路 · 按顺序 · 1 条线路已删除');
    expect(subtitle, findsOneWidget);
    expect(tester.widget<Text>(subtitle).style?.color, AppColors.warning);
  });

  testWidgets('保存预设：池子里有已删除的供应商就拒绝并列出全部', (tester) async {
    final s = await settings(host: 'http://server.example');
    final client = MockClient(
      (request) async => _json(200, {'providers': poolProviders}),
    );
    const stalePool = SessionProviderSelection(
      protocol: 'anthropic',
      candidates: [
        SessionProviderCandidate(
          providerId: 'cheap',
          model: 'glm-4.5-flash',
          priority: 1,
          cli: 'claude',
        ),
        SessionProviderCandidate(
          providerId: 'deadbeef01',
          model: 'glm-5.2',
          priority: 2,
          cli: 'claude',
        ),
      ],
      maxAttempts: 2,
      sticky: false,
    );
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: '',
        effort: 'medium',
        providerSelection: stalePool,
        settings: s,
        httpClient: client,
        cliAvailability: const {SessionCli.claude: true},
      ),
      out,
    );

    final savePreset = find.byKey(const Key('run-preset-save'));
    await tester.ensureVisible(savePreset);
    await tester.tap(savePreset);
    await tester.pumpAndSettle();
    // 拦在命名框之前：坏池子不该先让用户起名字。
    expect(find.byKey(const Key('run-preset-name')), findsNothing);
    expect(
      find.textContaining('这些线路已被删除：deadbeef（claude）'),
      findsOneWidget,
    );
    final raw = (await SharedPreferences.getInstance()).getString(
      runConfigPresetKey,
    );
    expect(raw, isNull);
  });

  testWidgets('更新预设：池子里有已删除的供应商同样拒绝', (tester) async {
    final s = await settings(host: 'http://server.example');
    await RunConfigPresetStore().save(
      RunConfigPreset(
        id: 'p-update-stale',
        name: '待更新',
        protocol: 'anthropic',
        rows: [
          RunPoolRow(lane: 'claude', providerId: 'cheap'),
          RunPoolRow(lane: 'claude', providerId: 'deadbeef01'),
        ],
        pickOrder: RunPickOrder.order,
        tiering: RunTiering.jev,
        maxAttempts: 2,
        sticky: true,
        savedAt: 1,
      ),
    );
    const stalePool = SessionProviderSelection(
      protocol: 'anthropic',
      candidates: [
        SessionProviderCandidate(
          providerId: 'cheap',
          model: 'glm-4.5-flash',
          priority: 1,
          cli: 'claude',
        ),
        SessionProviderCandidate(
          providerId: 'deadbeef01',
          model: 'glm-5.2',
          priority: 2,
          cli: 'claude',
        ),
      ],
      maxAttempts: 2,
      sticky: false,
    );
    final client = MockClient(
      (request) async => _json(200, {'providers': poolProviders}),
    );
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: '',
        effort: 'medium',
        providerSelection: stalePool.withPreset('p-update-stale'),
        settings: s,
        httpClient: client,
        cliAvailability: const {SessionCli.claude: true},
      ),
      out,
    );

    final update = find.byKey(const Key('run-preset-update'));
    await tester.ensureVisible(update);
    await tester.tap(update);
    await tester.pumpAndSettle();
    // 连「更新预设？」的确认框都不弹。
    expect(find.text('更新预设？'), findsNothing);
    expect(
      find.textContaining('这些线路已被删除：deadbeef（claude）'),
      findsOneWidget,
    );
  });

  testWidgets('套用被拦：提示一次列出全部已删除线路', (tester) async {
    final s = await settings(host: 'http://server.example');
    await RunConfigPresetStore().save(
      RunConfigPreset(
        id: 'stale-many',
        name: '丢了两条',
        protocol: 'anthropic',
        rows: [
          RunPoolRow(lane: 'claude', providerId: 'cheap'),
          RunPoolRow(lane: 'claude', providerId: 'deadbeef01'),
          RunPoolRow(lane: 'claude', providerId: 'cafebabe02'),
        ],
        pickOrder: RunPickOrder.order,
        tiering: RunTiering.jev,
        maxAttempts: 3,
        sticky: true,
        savedAt: 1,
      ),
    );
    final client = MockClient(
      (request) async => _json(200, {'providers': poolProviders}),
    );
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: '',
        effort: 'medium',
        providerSelection: pool,
        settings: s,
        httpClient: client,
        cliAvailability: const {SessionCli.claude: true},
      ),
      out,
    );

    await tester.tap(find.byKey(const Key('run-preset-choose')));
    await tester.pumpAndSettle();
    expect(find.textContaining('2 条线路已删除'), findsOneWidget);
    await tester.tap(find.text('丢了两条'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('套用').last);
    await tester.pumpAndSettle();
    expect(
      find.textContaining(
        '预设中的这些线路已不可用：deadbeef（claude）、cafebabe（claude）',
      ),
      findsOneWidget,
    );
    expect(find.byKey(const Key('run-pool-row-claude:cheap')), findsOneWidget);
    expect(
      find.byKey(const Key('run-pool-row-claude:deadbeef01')),
      findsNothing,
    );
  });

  // ── 页头 chip ───────────────────────────────────────────────────────────

  testWidgets('chip：固定一条写 CLI · 线路 · 模型，自动挑选写池子条数', (tester) async {
    final s = await settings();
    final mgr = SessionManager(settings: s);
    final provider = ChatProvider(
      settings: s,
      sessionName: 's-chip',
      sessionCwd: '/tmp/x',
      quotaService: _NullQuotaService(s),
    );
    // SessionManager 有一条 5s 周期刷新，ChatService 还挂着重连定时器 ——
    // pending timer 的检查在 tearDown 之前，所以必须在测试体里收干净。
    var disposed = false;
    void disposeAll() {
      if (disposed) return;
      disposed = true;
      provider.dispose();
      mgr.dispose();
    }

    addTearDown(disposeAll);
    await tester.pumpWidget(
      MultiProvider(
        providers: [
          ChangeNotifierProvider<SessionManager>.value(value: mgr),
          ChangeNotifierProvider<ChatProvider>.value(value: provider),
        ],
        child: MaterialApp(
          home: Scaffold(
            body: Column(
              children: [
                RunChip(
                  sessionId: 's-chip',
                  cli: SessionCli.claude,
                  settings: s,
                ),
              ],
            ),
          ),
        ),
      ),
    );
    await tester.pump();
    // 线路段说「官方」（不是半中半英的「官方 Provider」），强度也是中文档名。
    expect(find.textContaining('Claude · 官方 · 默认 · 中'), findsOneWidget);

    // 会话切到自动挑选：chip 说「⚡ 自动 · 按顺序 · N 条」。
    provider.applyProviderSwitch(
      const SessionCliConfig(cli: SessionCli.claude, providerSelection: pool),
    );
    await tester.pump();
    expect(find.textContaining('⚡ 自动 · 按顺序 · 2 条'), findsOneWidget);

    // 池子来自预设：同 Web 线路药丸，预设名摆在「自动」后面。
    runConfigPresetCatalog.value = [
      {
        'id': 'p-daily',
        'name': '日常双线路',
        'protocol': 'anthropic',
        'candidates': [
          {'providerId': 'cheap', 'model': 'glm-4.5-flash', 'priority': 1},
          {'providerId': 'strong', 'model': 'glm-5.2', 'priority': 2},
        ],
      },
    ];
    await tester.pump();
    expect(
      find.textContaining('⚡ 自动 · 日常双线路 · 按顺序 · 2 条'),
      findsOneWidget,
    );

    await tester.pumpWidget(const SizedBox());
    disposeAll();
  });

  // ── 文案与折叠 ──────────────────────────────────────────────────────────

  test('车道标签只展示产品名（镜像 Web cliChoiceLabel）', () {
    expect(cliChoiceLabel('claude'), 'Claude');
    expect(cliChoiceLabel('claude-exp'), 'Claude');
    expect(cliChoiceLabel('codex'), 'Codex');
    expect(cliChoiceLabel('codex-exp'), 'Codex');
    expect(cliChoiceLabel('opencode'), 'OpenCode');
    expect(cliChoiceLabel('zcode'), 'ZCode');
    expect(cliChoiceLabel('kimi'), 'Kimi Code');
  });

  test('chip 的强度写中文档名，不写 wire 值', () {
    expect(effortChipLabel(SessionCli.claude, 'medium'), '中');
    expect(effortChipLabel(SessionCli.claude, 'xhigh'), '超高');
    expect(
      effortChipLabel(SessionCli.claude, ''),
      '中',
      reason: '空串 = 车道默认 medium',
    );
    expect(effortChipLabel(SessionCli.codexExp, 'minimal'), '最低');
    expect(
      effortChipLabel(SessionCli.zcode, 'medium'),
      '',
      reason: '不支持强度的车道不写',
    );
  });

  test('chip 的线路段把「官方 Provider」收成「官方」', () {
    expect(runProviderChipLabel('', providers: const []), '官方');
    expect(runProviderChipLabel(null, providers: const []), '官方');
    expect(
      runProviderChipLabel(
        'relay',
        providers: const [
          {'id': 'relay', 'name': 'Zhipu'},
        ],
      ),
      'Zhipu',
    );
  });

  testWidgets('未安装的车道默认折起来，点开才铺出来', (tester) async {
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: _claudeProviders,
        provider: 'relay',
        model: '',
        effort: 'medium',
      ),
      out,
    );

    // 只有会话现在这条能用：其余全折在「▸ 未安装的 N 个」底下。
    expect(find.byKey(const Key('run-cli-option-claude')), findsOneWidget);
    expect(find.byKey(const Key('run-cli-option-codex')), findsNothing);
    expect(find.byKey(const Key('run-cli-option-opencode')), findsNothing);
    expect(find.textContaining('未安装的'), findsOneWidget);

    await tester.tap(find.byKey(const Key('run-cli-unavailable-toggle')));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('run-cli-option-codex')), findsOneWidget);
    expect(find.byKey(const Key('run-cli-option-opencode')), findsOneWidget);
    expect(find.textContaining('未安装的'), findsOneWidget, reason: '计数行还在，只是换成 ▾');

    // 再点一次收回去。
    await tester.tap(find.byKey(const Key('run-cli-unavailable-toggle')));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('run-cli-option-codex')), findsNothing);
  });

  testWidgets('行首车道菜单每个产品只提供一条现代车道', (tester) async {
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: poolProviders,
        provider: 'cheap',
        model: 'glm-4.5-flash',
        effort: 'medium',
        providerSelection: pool,
      ),
      out,
    );

    await tester.tap(find.byKey(const Key('run-pool-lane-claude:cheap')));
    await tester.pumpAndSettle();
    final items = tester
        .widgetList<PopupMenuItem<String>>(find.byType(PopupMenuItem<String>))
        .map((item) => item.value)
        .toList();
    expect(items, containsAll(['claude', 'codex']));
    expect(items, isNot(contains('codex-exp')));
    expect(find.text('Codex'), findsOneWidget);
    expect(find.text('Kimi Code'), findsOneWidget);
    expect(find.text('OpenCode'), findsOneWidget);
  });

  // ── 子 agent：常驻卡片 / 首次引导 / 同步 ────────────────────────────────

  testWidgets('子 agent 常驻卡片：不展开「高级」也能选线路和模型', (tester) async {
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: _claudeProviders,
        provider: 'relay',
        model: '',
        effort: 'medium',
      ),
      out,
    );

    expect(find.byKey(const ValueKey('run-subagent-section')), findsOneWidget);
    expect(find.text('子 agent'), findsOneWidget);
    expect(find.text('跟随主线路'), findsOneWidget);
    expect(find.byKey(const Key('run-subagent-provider')), findsOneWidget);
    expect(find.byKey(const Key('run-subagent-model')), findsOneWidget);
    expect(find.byKey(const ValueKey('run-subagent-sync')), findsOneWidget);
    expect(
      find.byKey(const ValueKey('run-subagent-sync-status')),
      findsOneWidget,
    );

    // 「高级」还在（claude 支持 CLI Agent），但子 agent 已经不在里面了。
    expect(find.byKey(const ValueKey('run-advanced-toggle')), findsOneWidget);
    await tester.ensureVisible(
      find.byKey(const ValueKey('run-advanced-toggle')),
    );
    await tester.tap(find.byKey(const ValueKey('run-advanced-toggle')));
    await tester.pumpAndSettle();
    expect(find.text('Claude Agent'), findsOneWidget);
    expect(find.byKey(const Key('run-subagent-provider')), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('首次引导：第一次打开显示，点「知道了」后记住不再出现', (tester) async {
    // 这个用例专测「没看过」的形态，把 setUp 里那份「已看过」清掉。
    SharedPreferences.setMockInitialValues({
      'multicc_host': 'http://127.0.0.1:1',
      'multicc_token': '',
    });
    const sheet = RunConfigSheet(
      cli: SessionCli.claude,
      providers: _claudeProviders,
      provider: 'relay',
      model: '',
      effort: 'medium',
    );
    final out = _Captured();
    await _open(tester, sheet, out);

    expect(find.byKey(const ValueKey('run-subagent-section')), findsOneWidget);
    expect(find.byKey(const ValueKey('run-subagent-guide')), findsOneWidget);
    expect(find.text('新功能：子 agent 可以单独选线路和模型'), findsOneWidget);

    final dismiss = find.byKey(const ValueKey('run-subagent-guide-dismiss'));
    await tester.ensureVisible(dismiss);
    await tester.tap(dismiss);
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('run-subagent-guide')), findsNothing);

    final prefs = await SharedPreferences.getInstance();
    expect(prefs.getBool(runConfigSubagentGuideKey), isTrue);

    // 关掉面板再打开：同一个 key 已经记住，引导不再出现。
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pumpAndSettle();
    await _open(tester, sheet, out);
    expect(find.byKey(const ValueKey('run-subagent-guide')), findsNothing);
    expect(tester.takeException(), isNull);
  });

  testWidgets('首次引导：动手改子 agent 线路也算看过，收起并记住', (tester) async {
    SharedPreferences.setMockInitialValues({
      'multicc_host': 'http://127.0.0.1:1',
      'multicc_token': '',
    });
    final out = _Captured();
    await _open(
      tester,
      const RunConfigSheet(
        cli: SessionCli.claude,
        providers: _claudeProviders,
        provider: 'relay',
        model: '',
        effort: 'medium',
      ),
      out,
    );
    expect(find.byKey(const ValueKey('run-subagent-guide')), findsOneWidget);

    await tester.ensureVisible(find.byKey(const Key('run-subagent-provider')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('run-subagent-provider')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Zhipu').last);
    await tester.pumpAndSettle();

    expect(find.byKey(const ValueKey('run-subagent-guide')), findsNothing);
    final prefs = await SharedPreferences.getInstance();
    expect(prefs.getBool(runConfigSubagentGuideKey), isTrue);
    expect(tester.takeException(), isNull);
  });

  testWidgets('同步开关：勾选后先 dry run，统计写在状态行', (tester) async {
    final s = await settings(host: 'http://server.example');
    final requests = <http.Request>[];
    final client = MockClient((request) async {
      requests.add(request);
      if (request.url.path == '/api/subagent-defaults') {
        return _json(200, {
          'ok': true,
          'defaults': {'claude': null, 'codex': null},
        });
      }
      if (request.url.path == '/api/subagent-defaults/sync') {
        return _json(200, {
          'ok': true,
          'dryRun': true,
          'family': 'claude',
          'subagent': {'providerId': 'relay', 'model': 'glm-5.2'},
          'defaults': {
            'claude': {'providerId': 'relay', 'model': 'glm-5.2'},
            'codex': null,
          },
          'counts': {
            'applied': 2,
            'deferred': 1,
            'unchanged': 0,
            'skipped': 3,
            'kept': 4,
          },
          'sessions': [],
          'truncated': false,
        });
      }
      return _json(404, {'error': 'not found'});
    });
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: _claudeProviders,
        provider: 'relay',
        model: '',
        effort: 'medium',
        settings: s,
        httpClient: client,
      ),
      out,
    );

    // 先选一套子任务配置，勾同步时带的就是这一套。
    await tester.ensureVisible(find.byKey(const Key('run-subagent-provider')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('run-subagent-provider')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Zhipu').last);
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('run-subagent-model')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('glm-5.2').last);
    await tester.pumpAndSettle();

    final sync = find.byKey(const ValueKey('run-subagent-sync'));
    await tester.ensureVisible(sync);
    await tester.tap(sync);
    await tester.pump();
    // 防抖 350ms；再 settle 掉 mock 的异步回执。
    await tester.pump(const Duration(milliseconds: 400));
    await tester.pumpAndSettle();

    final posts = requests
        .where((request) => request.url.path == '/api/subagent-defaults/sync')
        .toList();
    expect(posts, hasLength(1));
    final body = jsonDecode(posts.single.body) as Map<String, dynamic>;
    expect(body['cli'], 'claude');
    expect(body['dryRun'], isTrue);
    expect(body['subagent'], {'providerId': 'relay', 'model': 'glm-5.2'});

    // 单独设置过的任务不会被同步改掉：预览里必须把它们和「跳过」一起说清楚。
    expect(find.textContaining('将更新 3 个任务'), findsOneWidget);
    expect(find.textContaining('4 个单独设置过的保持不变'), findsOneWidget);
    expect(find.textContaining('3 个跳过'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('同步开关：没有需要更新的任务时说清楚，仍带上 kept/skipped', (
    tester,
  ) async {
    final s = await settings(host: 'http://server.example');
    final client = MockClient((request) async {
      if (request.url.path == '/api/subagent-defaults') {
        return _json(200, {
          'ok': true,
          'defaults': {'claude': null, 'codex': null},
        });
      }
      if (request.url.path == '/api/subagent-defaults/sync') {
        return _json(200, {
          'ok': true,
          'dryRun': true,
          'family': 'claude',
          'subagent': {'providerId': 'relay', 'model': 'glm-5.2'},
          'defaults': {'claude': null, 'codex': null},
          'counts': {
            'applied': 0,
            'deferred': 0,
            'unchanged': 2,
            'skipped': 1,
            'kept': 3,
          },
          'sessions': [],
          'truncated': false,
        });
      }
      return _json(404, {'error': 'not found'});
    });
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: _claudeProviders,
        provider: 'relay',
        model: '',
        effort: 'medium',
        settings: s,
        httpClient: client,
      ),
      out,
    );

    await tester.ensureVisible(find.byKey(const Key('run-subagent-provider')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('run-subagent-provider')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Zhipu').last);
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('run-subagent-model')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('glm-5.2').last);
    await tester.pumpAndSettle();

    final sync = find.byKey(const ValueKey('run-subagent-sync'));
    await tester.ensureVisible(sync);
    await tester.tap(sync);
    await tester.pump(const Duration(milliseconds: 400));
    await tester.pumpAndSettle();

    expect(find.textContaining('没有需要更新的任务'), findsOneWidget);
    expect(find.textContaining('3 个单独设置过的保持不变'), findsOneWidget);
    expect(find.textContaining('1 个跳过'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('同步开关：服务端 503 时收起开关并说明旧原生模块重启即可', (tester) async {
    final s = await settings(host: 'http://server.example');
    final client = MockClient((request) async {
      if (request.url.path == '/api/subagent-defaults') {
        return _json(200, {
          'ok': true,
          'defaults': {'claude': null, 'codex': null},
        });
      }
      if (request.url.path == '/api/subagent-defaults/sync') {
        return _json(503, {
          'error': 'rust backend unavailable',
          'code': 'rust_backend_unavailable',
        });
      }
      return _json(404, {'error': 'not found'});
    });
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: _claudeProviders,
        provider: 'relay',
        model: '',
        effort: 'medium',
        settings: s,
        httpClient: client,
      ),
      out,
    );

    // 先选一套子任务配置：随主时同步开关本来就不可勾，只有设了路由才会发请求。
    await tester.ensureVisible(find.byKey(const Key('run-subagent-provider')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('run-subagent-provider')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Zhipu').last);
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('run-subagent-model')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('glm-5.2').last);
    await tester.pumpAndSettle();

    final sync = find.byKey(const ValueKey('run-subagent-sync'));
    await tester.ensureVisible(sync);
    await tester.tap(sync);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    await tester.pumpAndSettle();

    expect(
      find.text(
        '服务端加载的原生模块是旧版本，暂不支持同步。'
        '重启一次 MultiCC 会自动按当前代码重新编译加载，之后改这个设置不需要再重启。',
      ),
      findsOneWidget,
    );
    final tile = tester.widget<CheckboxListTile>(sync);
    expect(tile.value, isFalse);
    expect(tile.onChanged, isNull);
    expect(tester.takeException(), isNull);
  });

  testWidgets('子 agent 三态：跟着全局默认的显示「跟随全局默认」，并给出「清除」', (
    tester,
  ) async {
    final s = await settings(host: 'http://server.example');
    final client = MockClient((request) async {
      if (request.url.path == '/api/subagent-defaults') {
        return _json(200, {
          'ok': true,
          'defaults': {
            'claude': {'providerId': 'relay', 'model': 'glm-5.2'},
            'codex': null,
          },
        });
      }
      return _json(404, {'error': 'not found'});
    });
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: _claudeProviders,
        provider: 'relay',
        model: '',
        effort: 'medium',
        subProviderId: 'relay',
        subModel: 'glm-5.2',
        subInherited: true,
        settings: s,
        httpClient: client,
      ),
      _Captured(),
    );
    expect(find.text('跟随全局默认'), findsOneWidget);
    final line = tester.widget<Text>(
      find.byKey(const ValueKey('run-subagent-default-line')),
    );
    expect(line.data, '全局默认：Zhipu · glm-5.2');
    expect(
      find.byKey(const ValueKey('run-subagent-clear-default')),
      findsOneWidget,
    );
    expect(tester.takeException(), isNull);
  });

  testWidgets('子 agent 随主：同步只用来「设」全局默认，开关不可勾', (tester) async {
    final s = await settings(host: 'http://server.example');
    final client = MockClient((request) async {
      if (request.url.path == '/api/subagent-defaults') {
        return _json(200, {
          'ok': true,
          'defaults': {
            'claude': {'providerId': 'relay', 'model': 'glm-5.2'},
            'codex': null,
          },
        });
      }
      return _json(404, {'error': 'not found'});
    });
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: _claudeProviders,
        provider: 'relay',
        model: '',
        effort: 'medium',
        settings: s,
        httpClient: client,
      ),
      _Captured(),
    );
    expect(find.text('跟随主线路'), findsOneWidget);
    final tile = tester.widget<CheckboxListTile>(
      find.byKey(const ValueKey('run-subagent-sync')),
    );
    expect(tile.value, isFalse);
    expect(tile.onChanged, isNull);
    expect(tester.takeException(), isNull);
  });

  testWidgets('清除全局默认：先 dry run 报数并确认，确认后真清；跟着全局的选择器回随主', (
    tester,
  ) async {
    final s = await settings(host: 'http://server.example');
    final posts = <Map<String, dynamic>>[];
    final client = MockClient((request) async {
      if (request.url.path == '/api/subagent-defaults') {
        return _json(200, {
          'ok': true,
          'defaults': {
            'claude': {'providerId': 'relay', 'model': 'glm-5.2'},
            'codex': null,
          },
        });
      }
      if (request.url.path == '/api/subagent-defaults/sync') {
        final body = jsonDecode(request.body) as Map<String, dynamic>;
        posts.add(body);
        final dry = body['dryRun'] == true;
        return _json(200, {
          'ok': true,
          'dryRun': dry,
          'family': 'claude',
          'subagent': null,
          'defaults': dry
              ? {
                  'claude': {'providerId': 'relay', 'model': 'glm-5.2'},
                  'codex': null,
                }
              : {'claude': null, 'codex': null},
          'counts': {
            'applied': 2,
            'deferred': 1,
            'unchanged': 4,
            'skipped': 0,
            'kept': 5,
          },
          'sessions': [],
          'truncated': false,
        });
      }
      return _json(404, {'error': 'not found'});
    });
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.claude,
        providers: _claudeProviders,
        provider: 'relay',
        model: '',
        effort: 'medium',
        subProviderId: 'relay',
        subModel: 'glm-5.2',
        subInherited: true,
        settings: s,
        httpClient: client,
      ),
      out,
    );

    final clear = find.byKey(const ValueKey('run-subagent-clear-default'));
    await tester.ensureVisible(clear);
    await tester.tap(clear);
    await tester.pumpAndSettle();
    expect(find.text('清除 Claude Code 的全局子 agent？'), findsOneWidget);
    expect(find.textContaining('3 个跟随全局的任务会恢复随主'), findsOneWidget);
    expect(find.textContaining('单独设置过的 5 个任务不受影响'), findsOneWidget);

    // 取消：只做过 dry run，什么都没改。
    await tester.tap(find.byKey(const ValueKey('run-subagent-clear-cancel')));
    await tester.pumpAndSettle();
    expect(posts, hasLength(1));
    expect(posts.single['dryRun'], isTrue);
    expect(posts.single['subagent'], isNull);
    expect(find.text('跟随全局默认'), findsOneWidget);

    await tester.ensureVisible(clear);
    await tester.tap(clear);
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('run-subagent-clear-confirm')));
    await tester.pumpAndSettle();
    expect(posts, hasLength(3));
    expect(posts.last['dryRun'], isNot(true));
    expect(posts.last['subagent'], isNull);
    expect(find.textContaining('已清除全局子 agent，3 个任务恢复随主'), findsOneWidget);
    final line = tester.widget<Text>(
      find.byKey(const ValueKey('run-subagent-default-line')),
    );
    expect(line.data, '全局默认：未设置（新任务随主线路）');
    expect(find.byKey(const ValueKey('run-subagent-clear-default')), findsNothing);
    // 这个任务原来跟着全局默认：选择器回随主，保存时不会把旧线路当成自己的设置存回去。
    expect(find.text('跟随主线路'), findsOneWidget);
    await _save(tester);
    expect(out.value, isNotNull);
    expect(out.value!.subagent, isNull);
    expect(tester.takeException(), isNull);
  });

  testWidgets('保存成功后再发真正的同步：带刚保存的子任务设置，不带 dryRun', (
    tester,
  ) async {
    final s = await settings(host: 'http://server.example');
    final requests = <http.Request>[];
    final client = MockClient((request) async {
      requests.add(request);
      if (request.url.path == '/api/providers') {
        return _json(200, {'providers': _claudeProviders});
      }
      if (request.url.path == '/api/subagent-defaults') {
        return _json(200, {
          'ok': true,
          'defaults': {'claude': null, 'codex': null},
        });
      }
      if (request.url.path == '/api/subagent-defaults/sync') {
        final body = jsonDecode(request.body) as Map<String, dynamic>;
        return _json(200, {
          'ok': true,
          'dryRun': body['dryRun'] == true,
          'family': 'claude',
          'subagent': {'providerId': 'relay', 'model': 'glm-5.2'},
          'defaults': {
            'claude': {'providerId': 'relay', 'model': 'glm-5.2'},
            'codex': null,
          },
          'counts': {
            'applied': 2,
            'deferred': 0,
            'unchanged': 1,
            'skipped': 0,
          },
          'sessions': [],
          'truncated': false,
        });
      }
      return _json(404, {'error': 'not found'});
    });
    final manager = _RecordingRunConfigManager(s);
    try {
      await tester.pumpWidget(
        ChangeNotifierProvider<SessionManager>.value(
          value: manager,
          child: MaterialApp(
            home: Scaffold(
              body: Builder(
                builder: (context) => TextButton(
                  key: const Key('open-run-config'),
                  onPressed: () => openRunConfigSheet(
                    context,
                    settings: s,
                    sessionId: 'task-sync',
                    cli: SessionCli.claude,
                    httpClient: client,
                  ),
                  child: const Text('配置'),
                ),
              ),
            ),
          ),
        ),
      );
      await tester.tap(find.byKey(const Key('open-run-config')));
      await tester.pumpAndSettle();

      // 子任务：换到 Zhipu · glm-5.2，勾上同步。
      await tester.ensureVisible(find.byKey(const Key('run-subagent-provider')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('run-subagent-provider')));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Zhipu').last);
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('run-subagent-model')));
      await tester.pumpAndSettle();
      await tester.tap(find.text('glm-5.2').last);
      await tester.pumpAndSettle();
      final sync = find.byKey(const ValueKey('run-subagent-sync'));
      await tester.ensureVisible(sync);
      await tester.tap(sync);
      await tester.pump(const Duration(milliseconds: 400));
      await tester.pumpAndSettle();

      await _save(tester);

      // 保存先落盘（这次会话自己的配置）……
      expect(manager.saves, hasLength(1));
      expect(manager.saves.single['subagentProvider'], 'relay');
      expect(manager.saves.single['subagentModel'], 'glm-5.2');

      // ……然后才补发真正的同步（第二次 POST，这次没有 dryRun）。
      final posts = requests
          .where((request) => request.url.path == '/api/subagent-defaults/sync')
          .toList();
      expect(posts, hasLength(2));
      final real = jsonDecode(posts.last.body) as Map<String, dynamic>;
      expect(real['cli'], 'claude');
      expect(real.containsKey('dryRun'), isFalse);
      expect(real['subagent'], {'providerId': 'relay', 'model': 'glm-5.2'});

      // 第一颗「已保存」SnackBar 让位之后，同步结果的那一颗会接着显示。
      await tester.pump(const Duration(seconds: 5));
      await tester.pumpAndSettle();
      expect(find.textContaining('子 agent 同步完成'), findsOneWidget);
      expect(tester.takeException(), isNull);
    } finally {
      await tester.pumpWidget(const SizedBox.shrink());
      manager.dispose();
    }
  });

  // ── 换车道时的子 agent 家族默认 ──────────────────────────────────────────

  const codexProviders = <Map<String, dynamic>>[
    {
      'id': 'codex-official',
      'name': 'Codex 官方',
      'protocol': 'openai',
      'modelOptions': ['gpt-5'],
    },
  ];

  /// 两条车道各自的池 + 一份 Claude 家族默认（Codex 家族没有默认）。
  MockClient laneSwitchClient() => MockClient((request) async {
    if (request.url.path == '/api/providers') {
      final lane = request.url.queryParameters['cli'] ?? '';
      return _json(200, {
        'providers': lane.startsWith('claude')
            ? _claudeProviders
            : codexProviders,
      });
    }
    if (request.url.path == '/api/subagent-defaults') {
      return _json(200, {
        'ok': true,
        'defaults': {
          'claude': {'providerId': 'relay', 'model': 'glm-5.2'},
          'codex': null,
        },
      });
    }
    return _json(404, {'error': 'not found'});
  });

  Future<_Captured> switchFromCodex(
    WidgetTester tester,
    SessionCli target, {
    bool draft = false,
  }) async {
    final s = await settings(host: 'http://server.example');
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        cli: SessionCli.codexExp,
        providers: codexProviders,
        provider: 'codex-official',
        model: '',
        effort: 'medium',
        settings: s,
        httpClient: laneSwitchClient(),
        draft: draft,
        cliAvailability: {SessionCli.codex: true, target: true},
      ),
      out,
    );
    expect(find.text('跟随主线路'), findsOneWidget);
    final option = find.byKey(Key('run-cli-option-${target.name}'));
    await tester.ensureVisible(option);
    await tester.tap(option);
    await tester.pumpAndSettle();
    return out;
  }

  testWidgets('切换到内置执行器时跟随 AI 助手，不自动选择首个官方账号', (tester) async {
    final out = await switchFromCodex(tester, SessionCli.builtin);
    expect(find.text('默认（跟随 AI 助手配置）'), findsWidgets);
    await _save(tester);
    expect(out.value?.switchToCli, 'builtin');
    expect(out.value?.provider, '');
  });

  testWidgets('内置执行器选择 Command Code 本机源时，保留线路和带前缀的模型', (tester) async {
    final out = _Captured();
    await _open(tester, const RunConfigSheet(
      cli: SessionCli.builtin,
      providers: [{
        'id': 'builtin-commandcode', 'name': 'Command Code',
        'builtinSource': true, 'model': 'openai/gpt-5',
        'modelOptions': ['another', 'openai/gpt-5'],
      }],
      provider: 'builtin-opencode-go', model: '', effort: '',
    ), out);
    expect(find.textContaining('线路不可用，请重新选择'), findsOneWidget);
    final save = find.widgetWithText(ElevatedButton, '保存');
    expect(tester.widget<ElevatedButton>(save).onPressed, isNull);
    final picker = find.byType(DropdownButtonFormField<String>).first;
    await tester.ensureVisible(picker);
    await tester.tap(picker);
    await tester.pumpAndSettle();
    await tester.tap(find.textContaining('Command Code').last);
    await tester.pumpAndSettle();
    await _save(tester);
    expect(out.value?.provider, 'builtin-commandcode');
    expect(out.value?.model, 'openai/gpt-5');
  });

  testWidgets('会话面板：从 codex-exp 换到 claude，子 agent 套上 Claude 家族默认', (
    tester,
  ) async {
    final out = await switchFromCodex(tester, SessionCli.claude);
    // 换道后直接显示「跟随全局默认」，保存时带上这条路由 —— 不能发成显式
    // null 把服务端刚按 switch-cli 套上的默认抹掉。
    expect(find.text('跟随全局默认'), findsOneWidget);
    await _save(tester);
    expect(out.value?.switchToCli, 'claude');
    expect(out.value?.subagent?.providerId, 'relay');
    expect(out.value?.subagent?.model, 'glm-5.2');
    expect(out.value?.subagentCleared, isFalse);
    expect(tester.takeException(), isNull);
  });

  testWidgets('草稿面板：换到 Claude 家族车道时预填家族默认', (tester) async {
    final out = await switchFromCodex(tester, SessionCli.claude, draft: true);
    expect(find.text('跟随全局默认'), findsOneWidget);
    final line = tester.widget<Text>(
      find.byKey(const ValueKey('run-subagent-default-line')),
    );
    expect(line.data, '全局默认：Zhipu · glm-5.2');
    await _save(tester);
    expect(out.value?.subagent?.providerId, 'relay');
    expect(out.value?.subagent?.model, 'glm-5.2');
    expect(tester.takeException(), isNull);
  });

  testWidgets('同一家族内换道：旧 claude-exp 会话换到 claude，子 agent 不被重置', (
    tester,
  ) async {
    final s = await settings(host: 'http://server.example');
    final client = MockClient((request) async {
      if (request.url.path == '/api/providers') {
        return _json(200, {'providers': _claudeProviders});
      }
      if (request.url.path == '/api/subagent-defaults') {
        return _json(200, {
          'ok': true,
          'defaults': {'claude': null, 'codex': null},
        });
      }
      return _json(404, {'error': 'not found'});
    });
    final out = _Captured();
    await _open(
      tester,
      RunConfigSheet(
        // 旧会话仍可能带着退役 id 落盘，切到现代 id 不能把设置清成随主。
        cli: SessionCli.claudeExp,
        providers: _claudeProviders,
        provider: 'relay',
        model: '',
        effort: 'medium',
        subProviderId: 'relay',
        subModel: 'glm-5.2',
        subInherited: false,
        settings: s,
        httpClient: client,
        cliAvailability: const {SessionCli.claude: true},
      ),
      out,
    );
    expect(find.text('已单独设置'), findsOneWidget);

    await tester.ensureVisible(
      find.byKey(const Key('run-cli-option-claude')),
    );
    await tester.tap(find.byKey(const Key('run-cli-option-claude')));
    await tester.pumpAndSettle();

    // 线路池是家族共用的：同一家族内换道不该把这条自己的设置清成随主。
    expect(find.text('已单独设置'), findsOneWidget);
    await _save(tester);
    expect(out.value?.subagent?.providerId, 'relay');
    expect(out.value?.subagent?.model, 'glm-5.2');
    expect(tester.takeException(), isNull);
  });
}

/// 走 openRunConfigSheet 那条真保存流程：只记录写下来的配置，不发网络。
class _RecordingRunConfigManager extends SessionManager {
  _RecordingRunConfigManager(SettingsService settings) : super(settings: settings);

  final saves = <Map<String, Object?>>[];

  @override
  Future<void> loadDashboard() async {}

  @override
  Future<SessionCliConfig> fetchSessionCliConfig(String id) async =>
      const SessionCliConfig(cli: SessionCli.claude);

  @override
  Future<void> updateSessionAIConfig(
    String id, {
    required String provider,
    required String model,
    required String effort,
    bool? claudeWorkflow,
    bool? preferSubtasks,
    SessionProviderSelection? providerSelection,
    SessionSubagent? subagent,
    bool clearSubagent = false,
    String? agent,
    Map<String, String?>? cliAccounts,
  }) async {
    saves.add({
      'provider': provider,
      'model': model,
      'effort': effort,
      'subagentProvider': subagent?.providerId,
      'subagentModel': subagent?.model,
      'clearSubagent': clearSubagent,
      if (cliAccounts != null) 'cliAccounts': cliAccounts,
    });
  }
}

/// 额度查询全部同步回 null：真实现会打网络，收尾的 notifyListeners() 可能落在
/// 已 dispose 的 provider 上。
class _NullQuotaService extends QuotaService {
  _NullQuotaService(SettingsService settings) : super(settings: settings);

  @override
  Future<Map<String, dynamic>?> fetchArkQuota(String? baseUrl) async => null;
  @override
  Future<Map<String, dynamic>?> fetchKimiQuota(String? host) async => null;
  @override
  Future<Map<String, dynamic>?> fetchOpenCodeQuota() async => null;
  @override
  Future<Map<String, dynamic>?> fetchCodexQuota() async => null;
  @override
  Future<Map<String, dynamic>?> fetchQoderQuota() async => null;
  @override
  Future<Map<String, dynamic>?> fetchClaudeUsage({String? session, bool force = false}) async => null;
  @override
  Future<Map<String, dynamic>?> fetchIdleBars() async => null;
  @override
  Future<Map<String, dynamic>?> fetchProviderBalance(
    String appType,
    String providerId,
  ) async => null;
  @override
  Future<String?> fetchProviderBaseUrl(String sessionId) async => null;
}
