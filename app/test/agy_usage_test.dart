import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/models/usage_readout.dart';
import 'package:multicc_app/models/vendor_quota.dart';
import 'package:multicc_app/providers/chat_provider.dart';
import 'package:multicc_app/services/quota_service.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/widgets/chat_runtime_panels.dart';
import 'package:shared_preferences/shared_preferences.dart';

class _AgyQuotaStub extends QuotaService {
  _AgyQuotaStub(SettingsService settings) : super(settings: settings);

  final calls = <(String?, bool)>[];
  final gates = <String, Completer<Map<String, dynamic>?>>{};

  @override
  Future<Map<String, dynamic>?> fetchAgyQuota({
    bool force = false,
    String? accountId,
  }) {
    calls.add((accountId, force));
    final key = accountId ?? '';
    final gate = gates[key];
    if (gate != null) return gate.future;
    return Future.value({
      'status': 'ok',
      'bar': {
        'text': accountId == null
            ? '反重力 · 本机账号 ⟳'
            : '反重力 · 账号 $accountId ⟳',
        'color': accountId == null ? '#f85149' : '#58a6ff',
        'title': accountId ?? 'local',
      },
    });
  }

  @override
  Future<Map<String, dynamic>?> fetchClaudeUsage({
    String? session,
    bool force = false,
  }) async => null;
  @override
  Future<Map<String, dynamic>?> fetchQoderQuota() async => null;
  @override
  Future<Map<String, dynamic>?> fetchOpenCodeQuota() async => null;
  @override
  Future<Map<String, dynamic>?> fetchCodexQuota() async => null;
  @override
  Future<Map<String, dynamic>?> fetchArkQuota(String? baseUrl) async => null;
  @override
  Future<Map<String, dynamic>?> fetchKimiQuota(String? host) async => null;
  @override
  Future<Map<String, dynamic>?> fetchIdleBars() async => null;
  @override
  Future<String?> fetchProviderBaseUrl(String sessionId) async => null;
  @override
  Future<String?> fetchSessionAgyAccountId(String sessionId) async => null;
}

void main() {
  setUpAll(() => I18n.init('zh'));

  test('反重力上下文实测值优先于旧请求的用量', () {
    final usage = MessageUsage.fromJson({
      'input_tokens': 400, 'output_tokens': 10,
      'context_tokens': 220, 'context_window': 1000,
    });
    final result = ContextReadout.of(
      request: MessageUsage(inputTokens: 800), turn: usage, window: 2000,
    );
    expect(result.tokens, 220);
    expect(result.window, 1000);
    expect(result.exact, isTrue);
  });

  test('反重力额度栏按统一格式展开重置倒计时与同步时间', () {
    const now = 1700000000000;
    const reset5h = now + 2 * 3600000;
    const resetWk = now + 6 * 86400000;
    final view = vendorViewFromBar({
      'text': '反重力 · Gemini: 5h 91% {cd:$reset5h|5h} · 1wk 97% {cd:$resetWk|1wk} · {ago:$now} ⟳',
      'title': '反重力账号额度（agy /usage）\nGemini\n  5小时: 余量 91% · 已用 9% · {cd:$reset5h|5h} 后重置\n同步于 {ago:$now}\n点击 bar 刷新',
      'color': '#58a6ff',
      'action': null,
    }, now: now);
    expect(view, isNotNull);
    expect(view!.text, '反重力 · Gemini: 5h 91% 2h · 1wk 97% 6d · 刚刚 ⟳');
    expect(view.tooltip, contains('2h 后重置'));
    expect(view.tooltip, contains('同步于 刚刚'));
  });

  testWidgets('反重力额度栏显示数据并支持点击刷新', (tester) async {
    var taps = 0;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: ChatRuntimeNoticePanel(
      agyUsage: const VendorQuotaView('反重力 · Gemini: 5h 42% 2h · 1wk 98% 6d · 刚刚 ⟳', VendorQuotaColor.blue),
      onAgyQuotaTap: () => taps++,
    ))));
    expect(find.text('反重力 · Gemini: 5h 42% 2h · 1wk 98% 6d · 刚刚 ⟳'), findsOneWidget);
    await tester.tap(find.byKey(const Key('agy-quota-bar')));
    expect(taps, 1);
  });

  test('ChatProvider 按会话 agyAccountId 查询额度并在切换账号时丢弃旧在途响应', () async {
    SharedPreferences.setMockInitialValues({
      'multicc_host': 'http://127.0.0.1:1',
      'multicc_token': '',
    });
    final s = await SettingsService.getInstance();
    final stub = _AgyQuotaStub(s);
    final localGate = Completer<Map<String, dynamic>?>();
    stub.gates[''] = localGate;

    final provider = ChatProvider(
      settings: s,
      sessionName: 'test-agy-session',
      sessionCwd: '/tmp/x',
      quotaService: stub,
    );
    addTearDown(provider.dispose);

    // 切到 agy 默认账号（本机）——请求挂起在途
    provider.applyCliConfig(const SessionCliConfig(cli: SessionCli.agy));
    expect(stub.calls, [(null, false)]);

    // 切到借道 SSH 账号：应立即按新账号重新拉取
    provider.applyProviderSwitch(
      const SessionCliConfig(
        cli: SessionCli.agy,
        agyAccountId: '008c8b7ced2cdeb9',
      ),
    );
    await Future<void>.delayed(Duration.zero);
    expect(stub.calls, [(null, false), ('008c8b7ced2cdeb9', false)]);
    expect(provider.agyQuotaView?.text, '反重力 · 账号 008c8b7ced2cdeb9 ⟳');

    // 旧在途本机响应迟到，不能覆盖借道账号额度
    localGate.complete({
      'status': 'ok',
      'bar': {
        'text': '反重力 · 迟到的本机额度 ⟳',
        'color': '#f85149',
        'title': 'stale',
      },
    });
    await Future<void>.delayed(Duration.zero);
    expect(provider.agyQuotaView?.text, '反重力 · 账号 008c8b7ced2cdeb9 ⟳');

    // 手动强制刷新仍携带当前借道账号
    await provider.refreshAgyQuota(force: true);
    expect(stub.calls.last, ('008c8b7ced2cdeb9', true));
  });
}
