import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/widgets/message_bubble.dart';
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
    },
  );
}
