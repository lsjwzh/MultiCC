import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/services/transcript_live_folder.dart';
import 'package:multicc_app/widgets/message_bubble.dart';
import 'package:multicc_app/widgets/turn_progress_card.dart';
import 'package:shared_preferences/shared_preferences.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  setUpAll(() async {
    SharedPreferences.setMockInitialValues(const {});
    await SettingsService.getInstance();
    await I18n.init('zh');
  });

  testWidgets(
    'streaming bubble shows TurnProgressCard and keeps tool summary running between steps',
    (tester) async {
      final message = ChatMessage(
        role: MessageRole.assistant,
        content: '',
        isStreaming: true,
        toolCalls: [
          ToolCall(
            id: 't1',
            name: 'run_command',
            inputJson: '{"CommandLine":"cargo test"}',
            result: 'test result: ok. 12 passed; 0 failed',
            isDone: true,
          ),
        ],
        turnProgress: TurnProgress.fromJson({
          'phase': 'waiting',
          'stageLabel': '正在分析结果，准备下一步',
          'totalTools': 1,
          'completedTools': 1,
          'runningTools': 0,
          'failedTools': 0,
          'thought': '测试全部通过，准备进入发布步骤',
          'activeSummary': '运行 Rust 测试 → 12 passed',
          'entries': [
            {
              'id': 't1',
              'kind': 'tool',
              'category': 'verify',
              'toolName': 'run_command',
              'title': '运行 Rust 测试',
              'outcome': '12 passed',
              'status': 'done',
              'count': 1,
              'durationMs': 1500,
            },
          ],
        }),
      );

      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: SizedBox(width: 390, child: MessageBubble(message: message)),
          ),
        ),
      );

      expect(
        find.byKey(const ValueKey('live-turn-progress-card')),
        findsOneWidget,
      );
      expect(find.text('正在分析结果，准备下一步'), findsOneWidget);
      expect(find.text('测试全部通过，准备进入发布步骤'), findsOneWidget);
      expect(find.text('运行 Rust 测试'), findsOneWidget);
      expect(find.text('12 passed'), findsOneWidget);
      // Must NOT falsely say 处理步骤已完成 while the turn is still streaming.
      expect(find.text('AI 正在处理'), findsOneWidget);
      expect(find.text('处理步骤已完成'), findsNothing);
      // TurnProgressCard supersedes the raw single-line running-tool row.
      expect(
        find.byKey(const ValueKey('live-running-tool-row')),
        findsNothing,
      );
      expect(find.text('说人话'), findsOneWidget);
    },
  );

  testWidgets(
    'tapping 说人话 opens draggable and collapsible floating overlay',
    (tester) async {
      final progress = TurnProgress.fromJson({
        'phase': 'verify',
        'stageLabel': '正在执行验证',
        'totalTools': 3,
        'completedTools': 2,
        'runningTools': 1,
        'failedTools': 0,
        'thought': '正在验证发布脚本',
        'entries': [
          {
            'id': 't1',
            'kind': 'tool',
            'category': 'verify',
            'toolName': 'Bash',
            'title': '运行 Rust 测试',
            'outcome': '12 passed',
            'status': 'done',
            'count': 1,
          },
        ],
      })!;

      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: Center(
              child: TurnProgressCard(
                progress: progress,
                explainFetcher: ({required sessionId, messageId}) async => {
                  'ok': true,
                  'source': 'aux',
                  'model': 'gpt-4o-mini',
                  'isStreaming': true,
                  'headline': '正在验证发布前单测',
                  'doing': '刚跑完核心单测，正在检查工作区状态。',
                  'verified': ['Rust 单元测试 12 项通过'],
                  'next': '准备提交发布',
                },
              ),
            ),
          ),
        ),
      );

      await tester.tap(find.byKey(const ValueKey('turn-explain-btn')));
      await tester.pumpAndSettle();

      expect(find.byKey(const ValueKey('turn-explain-pop')), findsOneWidget);
      expect(find.text('正在验证发布前单测'), findsWidgets);
      expect(find.text('Rust 单元测试 12 项通过'), findsOneWidget);

      // Drag the header handle.
      final before = tester.getTopLeft(
        find.byKey(const ValueKey('turn-explain-pop')),
      );
      await tester.drag(
        find.byKey(const ValueKey('turn-explain-drag-handle')),
        const Offset(-40, 35),
      );
      await tester.pump();
      final after = tester.getTopLeft(
        find.byKey(const ValueKey('turn-explain-pop')),
      );
      expect(after.dy, greaterThan(before.dy));

      // Collapse hides body; expand brings it back.
      await tester.tap(find.byKey(const ValueKey('turn-explain-collapse')));
      await tester.pump();
      expect(find.text('Rust 单元测试 12 项通过'), findsNothing);

      await tester.tap(find.byKey(const ValueKey('turn-explain-collapse')));
      await tester.pump();
      expect(find.text('Rust 单元测试 12 项通过'), findsOneWidget);

      // Close dismisses overlay.
      await tester.tap(find.byKey(const ValueKey('turn-explain-close')));
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey('turn-explain-pop')), findsNothing);
    },
  );

  testWidgets('settled assistant bubble keeps the 说人话 summary button', (
    tester,
  ) async {
    final message = ChatMessage(
      role: MessageRole.assistant,
      content: '已完成项目检查。',
      isStreaming: false,
      turnProgress: TurnProgress.fromJson({
        'phase': 'output',
        'stageLabel': '已完成',
        'totalTools': 2,
        'completedTools': 2,
        'runningTools': 0,
        'failedTools': 0,
        'thought': '检查结果已汇总',
        'entries': [
          {
            'id': 't1',
            'kind': 'tool',
            'category': 'verify',
            'toolName': 'run_command',
            'title': '运行检查',
            'outcome': '通过',
            'status': 'done',
            'count': 1,
          },
        ],
      }),
    );

    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: SizedBox(width: 390, child: MessageBubble(message: message)),
        ),
      ),
    );

    expect(find.text('已完成项目检查。'), findsOneWidget);
    expect(find.text('执行过程摘要'), findsOneWidget);
    expect(find.text('说人话'), findsOneWidget);
    // Settled card starts collapsed so it doesn't occupy vertical space.
    expect(find.text('运行检查'), findsNothing);
    expect(find.text('检查结果已汇总'), findsNothing);

    // Tapping the header expands the details, and tapping again collapses them.
    await tester.tap(find.text('执行过程摘要'));
    await tester.pump();
    expect(find.text('运行检查'), findsOneWidget);
    expect(find.text('检查结果已汇总'), findsOneWidget);

    await tester.tap(find.text('执行过程摘要'));
    await tester.pump();
    expect(find.text('运行检查'), findsNothing);
  });

  testWidgets('settled pure-text assistant bubble exposes 说人话 button and TranscriptLiveFolder preserves turnProgress', (
    tester,
  ) async {
    final messages = <ChatMessage>[];
    final folder = TranscriptLiveFolder(
      messages: messages,
      cliOf: () => SessionCli.codex,
    );
    folder.partDelta({
      'delta': {
        'type': 'turn_progress',
        'progress': {
          'phase': 'verify',
          'stageLabel': '正在执行验证',
          'totalTools': 1,
          'completedTools': 1,
          'runningTools': 0,
          'failedTools': 0,
          'entries': [
            {
              'id': 't1',
              'kind': 'tool',
              'category': 'verify',
              'toolName': 'Bash',
              'title': '运行单测',
              'status': 'done',
              'count': 1,
            },
          ],
        },
      },
    });
    folder.partDelta({
      'delta': {'type': 'text', 'text': '已完成验证。'},
    });
    final liveMsg = folder.currentMsg!;
    folder.finishStreaming();
    expect(liveMsg.isStreaming, isFalse);
    expect(liveMsg.turnProgress, isNotNull);

    final pureText = ChatMessage(
      id: 'm-pure-flutter',
      role: MessageRole.assistant,
      content: '这是一段纯文字解释。',
      isStreaming: false,
    );
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: SizedBox(width: 390, child: MessageBubble(message: pureText)),
        ),
      ),
    );
    expect(find.text('说人话'), findsOneWidget);
  });
}
