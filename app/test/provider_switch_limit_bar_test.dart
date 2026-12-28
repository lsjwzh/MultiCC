import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/providers/chat_provider.dart';
import 'package:multicc_app/services/quota_service.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/widgets/chat_runtime_panels.dart';

/// Vendor quota fetch stub: the real one hits HTTP against the configured
/// host, and its terminal notifyListeners() would land on the disposed
/// provider after the test body ends (flutter_test's "test failed after it
/// had already completed"). A synchronous null return keeps the whole fetch
/// inside the body's microtasks, while the provider is still alive.
class _StubQuotaService extends QuotaService {
  _StubQuotaService(SettingsService settings) : super(settings: settings);

  final arkBaseUrls = <String?>[];
  final providerBalanceCalls = <String>[];
  final snapshotCalls = <String>[];
  final snapshotResponses = <String, Map<String, dynamic>>{};
  final snapshotGateQueues = <String, List<Completer<Map<String, dynamic>?>>>{};
  final balanceGates = <String, Completer<Map<String, dynamic>?>>{};
  final claudeCalls = <bool>[];

  @override
  Future<Map<String, dynamic>?> fetchClaudeUsage({
    String? session,
    bool force = false,
  }) async {
    claudeCalls.add(force);
    return null;
  }

  /// ark baseUrl -> response; an unmapped url answers null (an unreachable
  /// host), which is what the existing tests rely on.
  final arkResponses = <String, Map<String, dynamic>>{};
  /// ark baseUrl -> gate: that host's fetch parks until the test completes it,
  /// so a switch can land while the response is still in flight.
  final arkGates = <String, Completer<Map<String, dynamic>?>>{};
  /// Answer `null` for every provider-balance query (a transient failure).
  bool failProviderBalance = false;

  @override
  Future<Map<String, dynamic>?> fetchProviderLimitSnapshot(
    String appType,
    String providerId,
  ) {
    final key = '$appType:$providerId';
    snapshotCalls.add(key);
    final queue = snapshotGateQueues[key];
    if (queue != null && queue.isNotEmpty) {
      return queue.removeAt(0).future;
    }
    return Future.value(snapshotResponses[key]);
  }

  @override
  Future<Map<String, dynamic>?> fetchArkQuota(String? baseUrl) {
    arkBaseUrls.add(baseUrl);
    final gate = arkGates[baseUrl ?? ''];
    if (gate != null) return gate.future;
    return Future.value(arkResponses[baseUrl ?? '']);
  }

  @override
  Future<Map<String, dynamic>?> fetchCodexQuota() async => {
    'status': 'ok',
    'bar': {
      'text': 'Host · 1wk 8%',
      'color': '#58a6ff',
      'title': 'host account',
    },
  };

  @override
  Future<Map<String, dynamic>?> fetchProviderBalance(
    String appType,
    String providerId,
  ) async {
    final key = '$appType:$providerId';
    providerBalanceCalls.add(key);
    final gate = balanceGates[key];
    if (gate != null) return gate.future;
    if (failProviderBalance) return null;
    if (providerId == 'deepseek') {
      return {
        'ok': true,
        'dto': {'kind': 'balance', 'provider': 'deepseek'},
        'bar': {
          'text': 'DeepSeek · ¥12.50',
          'color': '#3fb950',
          'title': 'provider balance',
        },
      };
    }
    if (providerId == 'official') {
      return {
        'ok': true,
        'dto': {'kind': 'window', 'provider': 'codex'},
        'bar': {
          'text': 'Selected Official · 1wk 23%',
          'color': '#58a6ff',
          'title': 'selected account',
        },
      };
    }
    return {
      'ok': true,
      'dto': {'kind': 'window', 'provider': 'codex'},
      'bar': {
        'text': 'Borrowed · 1wk 65%',
        'color': '#58a6ff',
        'title': 'lender account',
      },
    };
  }
}

/// Regression: switching provider in the app used to leave the limit bar on
/// the OLD provider until a reconnect or CLI switch, because a provider PATCH
/// (same CLI) triggers no WS broadcast. [ChatProvider.applyProviderSwitch] is
/// the app mirror of the web's updateProviderBtn() -> setProviderBaseUrl()
/// right after saveSession; these tests pin its gating flips.
///
/// Settings point at an unreachable port so the vendor quota fetches the
/// baseUrl change triggers fail fast and get swallowed (same harness trick as
/// chat_header_title_test). The provider must be disposed before the test body
/// ends - flutter_test checks pending timers inside the body.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => I18n.init('zh'));

  Future<SettingsService> settings() async {
    SharedPreferences.setMockInitialValues({
      'multicc_host': 'http://127.0.0.1:1',
      'multicc_token': '',
    });
    return SettingsService.getInstance();
  }

  SessionCliConfig configWith(String baseUrl) => SessionCliConfig(
    cli: SessionCli.claude,
    provider: 'p1',
    providerBaseUrl: baseUrl,
    model: 'm',
  );

  const autoSelection = SessionProviderSelection(
    protocol: 'anthropic',
    candidates: [
      SessionProviderCandidate(providerId: 'p1', priority: 1),
      SessionProviderCandidate(providerId: 'p2', priority: 2),
    ],
    maxAttempts: 2,
  );

  test(
    'applyProviderSwitch re-gates the bars immediately and notifies',
    () async {
      final s = await settings();
      final provider = ChatProvider(
        settings: s,
        sessionName: 'test-session',
        sessionCwd: '/tmp/x',
        quotaService: _StubQuotaService(s),
      );
      addTearDown(provider.dispose);

      // Cold start: no baseUrl learned yet -> official login, a Claude provider.
      expect(provider.providerBaseUrl, '');
      expect(provider.claudeLimitView, isNotNull);

      var notified = 0;
      provider.addListener(() => notified++);

      // Switch to a Zhipu provider: the Claude bar hides and the provider's own
      // window bar (the same glm-monitor surface the removed zhipu slot polled)
      // appears without any reconnect or CLI switch — one bar, not two.
      provider.applyProviderSwitch(
        configWith('https://open.bigmodel.cn/api/anthropic'),
      );
      expect(
        provider.providerBaseUrl,
        'https://open.bigmodel.cn/api/anthropic',
      );
      // A non-Claude provider must hide the Claude subscription bar.
      expect(provider.claudeLimitView, isNull);
      // The switch fired a provider-balance fetch whose continuation runs as a
      // microtask. Drain it while the provider is still alive — otherwise its
      // terminal notifyListeners() hits the disposed object after the body ends.
      await Future<void>.delayed(Duration.zero);
      expect(provider.limitView?.text, 'Borrowed · 1wk 65%');
      // Listeners repaint the bars at once.
      expect(notified, greaterThan(0));

      // And back to a Claude provider: the subscription bar flips back.
      provider.applyProviderSwitch(configWith('https://api.anthropic.com'));
      expect(provider.claudeLimitView, isNotNull);
      await Future<void>.delayed(Duration.zero);
    },
  );

  test('Ark quota fetch receives the active provider baseUrl', () async {
    final s = await settings();
    final quota = _StubQuotaService(s);
    final provider = ChatProvider(
      settings: s,
      sessionName: 'test-session',
      sessionCwd: '/tmp/x',
      quotaService: quota,
    );
    addTearDown(provider.dispose);

    provider.applyProviderSwitch(
      configWith('https://ark.cn-beijing.volces.com/api/coding'),
    );
    await Future<void>.delayed(Duration.zero);

    expect(
      quota.arkBaseUrls,
      contains('https://ark.cn-beijing.volces.com/api/coding'),
    );
    expect(provider.arkQuotaView, isNotNull);
  });

  test(
    'a failed provider-balance query keeps the last known good bar',
    () async {
      final s = await settings();
      final quota = _StubQuotaService(s);
      final provider = ChatProvider(
        settings: s,
        sessionName: 'test-session',
        sessionCwd: '/tmp/x',
        quotaService: quota,
      );
      addTearDown(provider.dispose);

      provider.applyProviderCatalog(const <Map<String, dynamic>>[
        {
          'id': 'deepseek',
          'appType': 'codex',
          'baseUrl': 'https://api.deepseek.com/v1',
        },
      ]);
      provider.applyCliConfig(
        const SessionCliConfig(
          cli: SessionCli.codex,
          provider: 'deepseek',
          providerBaseUrl: 'https://api.deepseek.com/v1',
          model: 'deepseek-test',
        ),
      );
      await Future<void>.delayed(Duration.zero);
      expect(provider.balanceView?.text, 'DeepSeek · ¥12.50');

      // The next query times out / answers ok:false. The web's
      // refreshProviderLimit returns on failure WITHOUT touching the bars (the
      // server even answers with its cached last-known-good bar for this
      // reason); nulling it here used to hide the chip until the user switched
      // provider or CLI again.
      quota.failProviderBalance = true;
      provider.refreshVendorQuotas();
      await Future<void>.delayed(Duration.zero);
      expect(provider.balanceView?.text, 'DeepSeek · ¥12.50');
    },
  );

  testWidgets('点击供应商限额和余额直接查询当前账号，失败后仍可重试', (tester) async {
    final s = await settings();
    final quota = _StubQuotaService(s);
    final provider = ChatProvider(
      settings: s,
      sessionName: 'test-session',
      sessionCwd: '/tmp/x',
      quotaService: quota,
    );
    try {
      final cached = <String, dynamic>{
        'type': 'provider_limit_updated',
        'appType': 'codex',
        'providerId': 'official',
        'updatedAt': 100,
        'stale': false,
        'dto': {'kind': 'window'},
        'bar': {
          'text': '1wk 70% ⟳',
          'states': {
            'loading': {'text': '正在查询窗口'},
          },
        },
      };
      quota.snapshotResponses['codex:official'] = cached;
      provider.applyCliConfig(
        const SessionCliConfig(
          cli: SessionCli.codex,
          provider: 'official',
          model: 'm',
        ),
      );
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: ListenableBuilder(
              listenable: provider,
              builder: (_, _) => ChatRuntimeNoticePanel(
                limit: provider.limitView,
                balance: provider.balanceView,
                onLimitTap: provider.onLimitTap,
                onBalanceTap: provider.onBalanceTap,
              ),
            ),
          ),
        ),
      );
      await tester.pump();
      expect(quota.providerBalanceCalls, isEmpty);
      expect(provider.onBalanceTap, isNull);
      final window = Completer<Map<String, dynamic>?>();
      quota.balanceGates['codex:official'] = window;
      await tester.tap(find.text('1wk 70% ⟳'));
      await tester.pump();
      await tester.tap(find.text('正在查询窗口'));
      expect(quota.snapshotCalls, ['codex:official']);
      expect(quota.providerBalanceCalls, ['codex:official']);
      window.complete({
        'ok': true,
        'snapshot': {
          ...cached,
          'updatedAt': 200,
          'bar': {'text': '1wk 65% ⟳'},
        },
      });
      await tester.pump();
      expect(find.text('1wk 65% ⟳'), findsOneWidget);

      provider.applyProviderSwitch(
        const SessionCliConfig(
          cli: SessionCli.codex,
          provider: 'deepseek',
          providerBaseUrl: 'https://api.deepseek.com/v1',
          model: 'm',
        ),
      );
      await tester.pump();
      expect(provider.onLimitTap, isNull);
      final balance = Completer<Map<String, dynamic>?>();
      quota.balanceGates['codex:deepseek'] = balance;
      await tester.tap(find.text('DeepSeek · ¥12.50'));
      await tester.pump();
      expect(find.text(t('loading')), findsOneWidget);
      balance.complete(null);
      await tester.pump();
      final retry = Completer<Map<String, dynamic>?>();
      quota.balanceGates['codex:deepseek'] = retry;
      await tester.tap(find.text('DeepSeek · ¥12.50'));
      await tester.pump();
      retry.complete({
        'ok': true,
        'dto': {'kind': 'balance'},
        'bar': {'text': 'DeepSeek · ¥11.00'},
      });
      await tester.pump();
      expect(find.text('DeepSeek · ¥11.00'), findsOneWidget);
      expect(quota.snapshotCalls, ['codex:official', 'codex:deepseek']);
      expect(quota.providerBalanceCalls, [
        'codex:official',
        'codex:deepseek',
        'codex:deepseek',
        'codex:deepseek',
      ]);
    } finally {
      provider.dispose();
    }
  });

  test('手动刷新优先于在途缓存读取，切换后旧请求不覆盖新供应商', () async {
    final s = await settings();
    final quota = _StubQuotaService(s);
    final provider = ChatProvider(
      settings: s,
      sessionName: 'test-session',
      sessionCwd: '/tmp/x',
      quotaService: quota,
    );
    addTearDown(provider.dispose);
    final cache = Completer<Map<String, dynamic>?>();
    quota.snapshotGateQueues['codex:official'] = [cache];
    provider.applyCliConfig(
      const SessionCliConfig(
        cli: SessionCli.codex,
        provider: 'official',
        model: 'm',
      ),
    );
    provider.applyProviderLimitSnapshot({
      'appType': 'codex',
      'providerId': 'official',
      'dto': {'kind': 'window'},
      'bar': {'text': '1wk 33%'},
    });
    final query = Completer<Map<String, dynamic>?>();
    quota.balanceGates['codex:official'] = query;
    final refresh = provider.onLimitTap!();
    cache.complete(null);
    await Future<void>.delayed(Duration.zero);
    expect(quota.providerBalanceCalls, ['codex:official']);
    provider.applyProviderSwitch(
      const SessionCliConfig(
        cli: SessionCli.codex,
        provider: 'borrowed',
        model: 'm',
      ),
    );
    await Future<void>.delayed(Duration.zero);
    query.complete({
      'ok': true,
      'dto': {'kind': 'window'},
      'bar': {'text': '1wk 25%'},
    });
    await refresh;
    expect(provider.limitView?.text, 'Borrowed · 1wk 65%');
  });

  test('a late vendor response cannot repaint the previous provider', () async {
    final s = await settings();
    final quota = _StubQuotaService(s);
    const codingPlan = 'https://ark.cn-beijing.volces.com/api/coding';
    const agentPlan = 'https://ark.cn-beijing.volces.com/api/plan';
    quota.arkResponses[agentPlan] = {
      'status': 'ok',
      'bar': {'text': 'Agent plan · 已用 5%', 'color': '#58a6ff'},
    };
    quota.arkGates[codingPlan] = Completer<Map<String, dynamic>?>();
    final provider = ChatProvider(
      settings: s,
      sessionName: 'test-session',
      sessionCwd: '/tmp/x',
      quotaService: quota,
    );
    addTearDown(provider.dispose);

    provider.applyProviderSwitch(configWith(codingPlan));
    await Future<void>.delayed(Duration.zero);
    // The coding-plan query is still open; the switch to the agent plan must
    // still issue its own query (a bare in-flight flag suppressed it, leaving
    // the bar blank after the switch had already wiped it).
    provider.applyProviderSwitch(configWith(agentPlan));
    await Future<void>.delayed(Duration.zero);
    expect(provider.arkQuotaView?.text, 'Agent plan · 已用 5%');

    // The old plan's answer lands now: it belongs to a provider this session
    // has left, so it is dropped instead of painting the previous account's
    // quota under the new plan.
    quota.arkGates[codingPlan]!.complete({
      'status': 'ok',
      'bar': {'text': 'Coding plan · 已用 12%', 'color': '#58a6ff'},
    });
    await Future<void>.delayed(Duration.zero);
    expect(provider.arkQuotaView?.text, 'Agent plan · 已用 5%');
  });

  test(
    'borrowed Codex shows the lender limit and hides the host account',
    () async {
      final s = await settings();
      final quota = _StubQuotaService(s);
      final provider = ChatProvider(
        settings: s,
        sessionName: 'test-session',
        sessionCwd: '/tmp/x',
        quotaService: quota,
      );
      addTearDown(provider.dispose);

      provider.applyCliConfig(
        const SessionCliConfig(
          cli: SessionCli.codex,
          provider: 'official',
          providerBaseUrl: '',
          model: 'gpt-test',
        ),
      );
      // Let the official provider query begin before switching identities.
      // Otherwise the cache lookup may still be pending when the revision
      // changes, correctly cancelling its now-stale balance request.
      await Future<void>.delayed(Duration.zero);
      expect(quota.providerBalanceCalls, ['codex:official']);
      provider.applyProviderSwitch(
        const SessionCliConfig(
          cli: SessionCli.codex,
          provider: 'borrowed',
          providerBaseUrl: 'https://relay.example/codex-proxy/official',
          model: 'gpt-test',
        ),
      );
      for (var i = 0; i < 3; i++) {
        await Future<void>.delayed(Duration.zero);
      }

      expect(quota.providerBalanceCalls, ['codex:official', 'codex:borrowed']);
      expect(provider.codexQuotaView, isNull);
      expect(provider.limitView?.text, 'Borrowed · 1wk 65%');
    },
  );

  test('rapid provider switch ignores the pending old snapshot lookup', () async {
    final s = await settings();
    final quota = _StubQuotaService(s);
    final provider = ChatProvider(
      settings: s,
      sessionName: 'test-session',
      sessionCwd: '/tmp/x',
      quotaService: quota,
    );
    addTearDown(provider.dispose);

    provider.applyCliConfig(
      const SessionCliConfig(
        cli: SessionCli.codex,
        provider: 'official',
        providerBaseUrl: '',
        model: 'gpt-test',
      ),
    );
    provider.applyProviderSwitch(
      const SessionCliConfig(
        cli: SessionCli.codex,
        provider: 'borrowed',
        providerBaseUrl: 'https://relay.example/codex-proxy/official',
        model: 'gpt-test',
      ),
    );
    for (var i = 0; i < 3; i++) {
      await Future<void>.delayed(Duration.zero);
    }
    expect(quota.providerBalanceCalls, ['codex:borrowed']);
    expect(provider.codexQuotaView, isNull);
    expect(provider.limitView?.text, 'Borrowed · 1wk 65%');
  });

  test(
    'Codex limit bar follows direct and Official Provider identity',
    () async {
      final s = await settings();
      final quota = _StubQuotaService(s);
      final provider = ChatProvider(
        settings: s,
        sessionName: 'test-session',
        sessionCwd: '/tmp/x',
        quotaService: quota,
      );
      addTearDown(provider.dispose);

      provider.applyProviderCatalog(const <Map<String, dynamic>>[
        {
          'id': 'deepseek',
          'appType': 'codex',
          'baseUrl': 'https://api.deepseek.com/v1',
          'isOfficial': false,
        },
        {
          'id': 'official',
          'appType': 'codex',
          'baseUrl': '',
          'isOfficial': true,
        },
      ]);
      provider.applyCliConfig(
        const SessionCliConfig(
          cli: SessionCli.codex,
          provider: 'deepseek',
          providerBaseUrl: 'https://api.deepseek.com/v1',
          model: 'deepseek-test',
        ),
      );
      await Future<void>.delayed(Duration.zero);

      expect(provider.codexQuotaView, isNull);
      expect(provider.limitView, isNull);
      expect(provider.balanceView?.text, 'DeepSeek · ¥12.50');

      provider.applyProviderSwitch(
        const SessionCliConfig(
          cli: SessionCli.codex,
          provider: 'official',
          providerBaseUrl: '',
          model: 'gpt-test',
        ),
      );
      await Future<void>.delayed(Duration.zero);

      expect(quota.providerBalanceCalls, ['codex:deepseek', 'codex:official']);
      expect(provider.codexQuotaView, isNull);
      expect(provider.balanceView, isNull);
      expect(provider.limitView?.text, 'Selected Official · 1wk 23%');

      provider.applyProviderSwitch(
        const SessionCliConfig(
          cli: SessionCli.codex,
          provider: 'official',
          providerSelection: autoSelection,
          model: 'gpt-test',
        ),
      );
      expect(provider.activeProviderId, isNull);
      expect(provider.codexQuotaView, isNull);
      expect(provider.limitView, isNull);
    },
  );

  test(
    'Auto policy choice is not actual until a physical route event',
    () async {
      final s = await settings();
      final provider = ChatProvider(
        settings: s,
        sessionName: 'test-session',
        sessionCwd: '/tmp/x',
        quotaService: _StubQuotaService(s),
      );
      addTearDown(provider.dispose);

      provider.applyProviderCatalog(const <Map<String, dynamic>>[
        {'id': 'p1', 'baseUrl': 'https://api.deepseek.com/anthropic'},
        {'id': 'p2', 'baseUrl': 'https://open.bigmodel.cn/api/anthropic'},
      ]);
      provider.applyProviderSwitch(
        const SessionCliConfig(
          cli: SessionCli.claude,
          provider: 'p1',
          providerName: 'Configured primary',
          providerBaseUrl: 'https://api.deepseek.com/anthropic',
          model: 'primary-model',
          providerSelection: autoSelection,
        ),
      );

      expect(provider.activeProviderId, isNull);
      expect(provider.activeProviderName, isNull);
      expect(provider.activeProviderModel, isNull);
      expect(provider.providerBaseUrl, isEmpty);

      provider.applyProviderRoutingEvent('provider_auto_route', const {
        'phase': 'switched',
        'providerId': 'p2',
        'providerName': 'Working backup',
        'model': 'backup-model',
      });
      expect(provider.activeProviderId, isNull);
      expect(provider.providerBaseUrl, isEmpty);

      provider.applyProviderRoutingEvent('provider_route_event', const {
        'phase': 'selected',
        'providerId': 'p2',
        'providerName': 'Working backup',
        'model': 'backup-model',
      });
      expect(provider.activeProviderId, 'p2');
      expect(provider.activeProviderName, 'Working backup');
      expect(provider.activeProviderModel, 'backup-model');
      expect(
        provider.providerBaseUrl,
        'https://open.bigmodel.cn/api/anthropic',
      );
      await Future<void>.delayed(Duration.zero);
      // The Zhipu account's windows arrive via the Provider balance query now.
      expect(provider.limitView?.text, 'Borrowed · 1wk 65%');
    },
  );

  test(
    'load-time baseUrl hydration keeps in-flight relay balance snapshot intact',
    () async {
      final s = await settings();
      final quota = _StubQuotaService(s);
      final gate = Completer<Map<String, dynamic>?>();
      quota.snapshotGateQueues['claude:prov-relay'] = [gate];
      final provider = ChatProvider(
        settings: s,
        sessionName: 'test-session',
        sessionCwd: '/tmp/x',
        quotaService: quota,
      );
      addTearDown(provider.dispose);

      // T1: concrete provider arrives before baseUrl is hydrated.
      provider.applyCliConfig(
        const SessionCliConfig(
          cli: SessionCli.claude,
          provider: 'prov-relay',
          providerBaseUrl: '',
          model: 'm',
        ),
      );
      expect(quota.snapshotCalls, ['claude:prov-relay']);

      // T2: baseUrl hydrates for the same concrete provider while T1 is in flight.
      provider.applyCliConfig(
        const SessionCliConfig(
          cli: SessionCli.claude,
          provider: 'prov-relay',
          providerBaseUrl: 'https://multicc.example.com/claude-proxy/abc/remote',
          model: 'm',
        ),
      );

      // T3: T1 snapshot lands and must NOT be discarded by a spurious revision bump.
      gate.complete({
        'type': 'provider_limit_updated',
        'ok': true,
        'appType': 'claude',
        'providerId': 'prov-relay',
        'kind': 'balance',
        'fetchedAt': 1000,
        'updatedAt': 1000,
        'stale': false,
        'bar': {'text': '\$37.00', 'color': '#58a6ff', 'title': '共享令牌余额'},
        'dto': {'kind': 'balance'},
      });
      for (var i = 0; i < 3; i++) {
        await Future<void>.delayed(Duration.zero);
      }
      expect(provider.balanceView?.text, '\$37.00');
    },
  );

  test(
    'window snapshot arriving before baseUrl hydration re-routes once relay URL arrives',
    () async {
      final s = await settings();
      final quota = _StubQuotaService(s);
      quota.snapshotResponses['claude:prov-relay-win'] = {
        'type': 'provider_limit_updated',
        'ok': true,
        'appType': 'claude',
        'providerId': 'prov-relay-win',
        'kind': 'window',
        'fetchedAt': 2000,
        'updatedAt': 2000,
        'stale': false,
        'bar': {
          'text': '5h 22% · 1wk-ALL 41%',
          'color': '#3fb950',
          'title': '窗口余量',
        },
        'dto': {'kind': 'window'},
      };
      final provider = ChatProvider(
        settings: s,
        sessionName: 'test-session',
        sessionCwd: '/tmp/x',
        quotaService: quota,
      );
      addTearDown(provider.dispose);

      // T1: baseUrl is '' -> window snapshot lands under Claude slot first.
      provider.applyCliConfig(
        const SessionCliConfig(
          cli: SessionCli.claude,
          provider: 'prov-relay-win',
          providerBaseUrl: '',
          model: 'm',
        ),
      );
      for (var i = 0; i < 3; i++) {
        await Future<void>.delayed(Duration.zero);
      }
      expect(provider.claudeLimitView?.text, '5h 22% · 1wk-ALL 41%');
      expect(provider.limitView, isNull);
      expect(provider.onLimitTap, isNull);
      await provider.handleClaudeQuotaTap();
      expect(quota.providerBalanceCalls, ['claude:prov-relay-win']);
      expect(quota.claudeCalls, isNot(contains(true)));

      // T2: relay baseUrl hydrates -> snapshot cleanly moves to activeProviderLimit.
      provider.applyCliConfig(
        const SessionCliConfig(
          cli: SessionCli.claude,
          provider: 'prov-relay-win',
          providerBaseUrl: 'https://multicc.example.com/claude-proxy/win/remote',
          model: 'm',
        ),
      );
      for (var i = 0; i < 3; i++) {
        await Future<void>.delayed(Duration.zero);
      }
      expect(provider.claudeLimitView, isNull);
      expect(provider.limitView?.text, '5h 22% · 1wk-ALL 41%');
    },
  );

  test(
    'stale in-flight fetch from earlier revision never blocks new revision fetch for same provider',
    () async {
      final s = await settings();
      final quota = _StubQuotaService(s);
      final gate1 = Completer<Map<String, dynamic>?>();
      final gate2 = Completer<Map<String, dynamic>?>();
      quota.snapshotGateQueues['claude:prov-a'] = [gate1, gate2];
      final provider = ChatProvider(
        settings: s,
        sessionName: 'test-session',
        sessionCwd: '/tmp/x',
        quotaService: quota,
      );
      addTearDown(provider.dispose);

      provider.applyCliConfig(
        const SessionCliConfig(
          cli: SessionCli.claude,
          provider: 'prov-a',
          providerBaseUrl: 'https://host-1.example.com',
          model: 'm',
        ),
      );
      expect(quota.snapshotCalls, ['claude:prov-a']);

      // Real URL change on same providerId bumps revision and must issue fetch #2.
      provider.applyProviderSwitch(
        const SessionCliConfig(
          cli: SessionCli.claude,
          provider: 'prov-a',
          providerBaseUrl: 'https://host-2.example.com',
          model: 'm',
        ),
      );
      expect(quota.snapshotCalls, ['claude:prov-a', 'claude:prov-a']);

      // Stale fetch #1 resolves first -> ignored.
      gate1.complete({
        'type': 'provider_limit_updated',
        'ok': true,
        'appType': 'claude',
        'providerId': 'prov-a',
        'kind': 'balance',
        'fetchedAt': 3000,
        'updatedAt': 3000,
        'stale': false,
        'bar': {'text': '\$1.00', 'color': '#d29922', 'title': 'old'},
        'dto': {'kind': 'balance'},
      });
      await Future<void>.delayed(Duration.zero);
      expect(provider.balanceView, isNull);

      // Fresh fetch #2 resolves -> painted.
      gate2.complete({
        'type': 'provider_limit_updated',
        'ok': true,
        'appType': 'claude',
        'providerId': 'prov-a',
        'kind': 'balance',
        'fetchedAt': 3001,
        'updatedAt': 3001,
        'stale': false,
        'bar': {'text': '\$19.50', 'color': '#d29922', 'title': 'new'},
        'dto': {'kind': 'balance'},
      });
      for (var i = 0; i < 3; i++) {
        await Future<void>.delayed(Duration.zero);
      }
      expect(provider.balanceView?.text, '\$19.50');
    },
  );
}
