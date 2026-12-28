import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/models/usage_readout.dart';
import 'package:multicc_app/widgets/message_bubble.dart';

void main() {
  // Narrow-phone lane: 320dp viewport, bubble maxWidth 92% => ~294dp.
  Future<void> pumpBubble(
    WidgetTester tester, {
    required ChatMessage message,
    double width = 320,
  }) async {
    tester.view.physicalSize = Size(width, 2400);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ListView(children: [MessageBubble(message: message)]),
        ),
      ),
    );
  }

  testWidgets(
    'Web2API marks estimates and unreported cache in both role views',
    (tester) async {
      await tester.runAsync(() => I18n.init('zh'));
      final raw = {
        'input_tokens': 9273,
        'output_tokens': 26,
        'context_tokens': 9000,
        'usageSource': 'gemini-web2api',
        'breakdownKnown': false,
      };
      final usage = MessageUsage.fromJson(raw);
      expect(ContextReadout.of(turn: usage).exact, isFalse);
      expect(ContextReadout.of(request: usage).exact, isFalse);
      expect(
        MessageUsage.fromJson({...raw, 'breakdownKnown': true}).estimated,
        isFalse,
      );
      expect(
        MessageUsage.fromJson({...raw, 'usageSource': 'other'}).estimated,
        isFalse,
      );
      final message = ChatMessage.fromHistory({
        'role': 'assistant',
        'content': 'done',
        'usage': raw,
        'roleUsage': {
          'main': {
            'inputTokens': 9273,
            'outputTokens': 26,
            'breakdownKnown': false,
          },
          'sub': {'inputTokens': 10, 'outputTokens': 20, 'cacheRead': 412},
        },
      });
      await pumpBubble(tester, message: message);
      expect(find.textContaining('↑入 ≈9.3k'), findsOneWidget);
      expect(find.textContaining('↓出 ≈26'), findsOneWidget);
      expect(find.text('缓存未上报'), findsOneWidget);
      expect(find.textContaining('♻读 412'), findsOneWidget);
      await tester.tap(find.byIcon(Icons.data_usage_rounded));
      await tester.pumpAndSettle();
      expect(
        find.text('输入 ≈9,273 · 输出 ≈26 · 缓存未上报'),
        findsOneWidget,
      );
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets('usage line and timing line both render when both exist', (
    tester,
  ) async {
    final message = ChatMessage(
      role: MessageRole.assistant,
      content: 'done',
      usage: MessageUsage(
        inputTokens: 9273,
        outputTokens: 1752,
        cacheReadTokens: 609536,
        cacheCreationTokens: 18432,
      ),
      durationMs: 71014,
    );
    await pumpBubble(tester, message: message);

    expect(find.textContaining('↑入'), findsOneWidget);
    expect(find.textContaining('↓出'), findsOneWidget);
    expect(find.textContaining('♻读'), findsOneWidget);
    expect(find.textContaining('♻写'), findsOneWidget);
    expect(
      find.textContaining(RegExp(r'🕐 \d{2}:\d{2}:\d{2}')),
      findsOneWidget,
    );
    expect(find.textContaining(RegExp(r'⏱ \d')), findsOneWidget);
  });

  testWidgets('usage alone renders; timing alone renders (no cross hiding)', (
    tester,
  ) async {
    await pumpBubble(
      tester,
      message: ChatMessage(
        role: MessageRole.assistant,
        content: 'usage only',
        usage: MessageUsage(inputTokens: 1234, outputTokens: 56),
      ),
    );
    expect(find.textContaining('↑入'), findsOneWidget);
    // 时间行现在两种模式都建（不再被 advancedMode / durationMs 挡着）：每条消息都
    // 有时间戳，所以时钟段总在 —— 与 Web 的 buildTimingLine 同一条判据
    // （hasTimestamp || hasDuration）。这条用例要的只是「两行互不遮蔽」，所以这里
    // 断言的是「没有 ⏱ 时长段」，时钟段在不在由上面那条用例管。
    expect(find.textContaining('⏱'), findsNothing);
    expect(find.textContaining('🕐'), findsOneWidget);

    await pumpBubble(
      tester,
      message: ChatMessage(
        role: MessageRole.assistant,
        content: 'timing only',
        durationMs: 45000,
      ),
    );
    expect(find.textContaining('↑入'), findsNothing);
    expect(find.textContaining('⏱'), findsOneWidget);
  });

  testWidgets('主 row always; 辅 row only for a separately routed sub model', (
    tester,
  ) async {
    Map<String, dynamic> history(String subProvider) => {
      'role': 'assistant',
      'content': 'x',
      'usage': {'input_tokens': 56, 'output_tokens': 5156},
      'roleUsage': {
        'main': {'inputTokens': 56, 'outputTokens': 5156, 'cacheRead': 2698338},
        'mainByProvider': [
          {'providerId': 'glm', 'model': 'glm-5'},
        ],
        'sub': {'inputTokens': 10, 'outputTokens': 900, 'cacheRead': 40000},
        'subByProvider': [
          {'providerId': subProvider, 'model': 'glm-5'},
        ],
      },
    };
    await pumpBubble(tester, message: ChatMessage.fromHistory(history('ds')));
    expect(find.text(t('usageRoleMain')), findsOneWidget);
    expect(find.text(t('usageRoleSub')), findsOneWidget);
    expect(find.textContaining('↑入'), findsNWidgets(2));
    expect(find.textContaining('2.70M'), findsOneWidget);

    await pumpBubble(tester, message: ChatMessage.fromHistory(history('glm')));
    expect(find.text(t('usageRoleSub')), findsNothing);
    expect(find.textContaining('↑入'), findsOneWidget);
    expect(find.textContaining('2.74M'), findsOneWidget);
  });

  testWidgets('long token counts on a narrow lane do not overflow the bubble', (
    tester,
  ) async {
    final message = ChatMessage(
      role: MessageRole.assistant,
      content: 'narrow',
      usage: MessageUsage(
        inputTokens: 1452302,
        outputTokens: 1109800,
        cacheReadTokens: 9876543,
        cacheCreationTokens: 7654321,
      ),
      durationMs: 771681,
    );
    await pumpBubble(tester, message: message, width: 320);

    expect(tester.takeException(), isNull);
  });

  testWidgets('跨天消息时间带日期，当天仍只显示时分秒', (tester) async {
    final now = DateTime.now();
    await pumpBubble(
      tester,
      message: ChatMessage(
        role: MessageRole.assistant,
        content: 'old',
        timestamp: DateTime(now.year - 1, 2, 3, 4, 5, 6),
        durationMs: 1,
      ),
    );
    expect(find.text('🕐 ${now.year - 1}-02-03 04:05:06'), findsOneWidget);

    await pumpBubble(
      tester,
      message: ChatMessage(
        role: MessageRole.assistant,
        content: 'today',
        timestamp: DateTime(now.year, now.month, now.day, 7, 8, 9),
        durationMs: 1,
      ),
    );
    expect(find.text('🕐 07:08:09'), findsOneWidget);
  });

  testWidgets('user bubble timing uses legible light text on blue bubble, right-aligned', (
    tester,
  ) async {
    final now = DateTime.now();
    await pumpBubble(
      tester,
      message: ChatMessage(
        role: MessageRole.user,
        content: '继续',
        timestamp: DateTime(now.year, now.month, now.day, 16, 4, 34),
      ),
    );
    final timingFinder = find.text('🕐 16:04:34');
    expect(timingFinder, findsOneWidget);
    final textWidget = tester.widget<Text>(timingFinder);
    final fg = textWidget.style?.color;
    expect(fg, isNotNull);
    // Composite fg over the user bubble's #0965cf background and check WCAG AA (>= 4.5:1).
    const bg = Color(0xFF0965cf);
    final blended = Color.alphaBlend(fg!, bg);
    final lumA = blended.computeLuminance();
    final lumB = bg.computeLuminance();
    final ratio = (lumA > lumB ? (lumA + 0.05) / (lumB + 0.05) : (lumB + 0.05) / (lumA + 0.05));
    expect(ratio, greaterThanOrEqualTo(4.5));

    final align = tester.widget<Align>(
      find.ancestor(of: timingFinder, matching: find.byType(Align)).first,
    );
    expect(align.alignment, Alignment.centerRight);
  });
}
