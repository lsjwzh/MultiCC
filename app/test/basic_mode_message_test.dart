import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/widgets/message_bubble.dart';
import 'package:multicc_app/widgets/tool_card.dart';
import 'package:shared_preferences/shared_preferences.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  setUpAll(() async {
    SharedPreferences.setMockInitialValues(const {});
    await SettingsService.getInstance();
    await I18n.init('zh');
  });

  testWidgets(
    'basic mode summarizes tool work and reveals raw details on tap',
    (tester) async {
      final message = ChatMessage(
        role: MessageRole.assistant,
        content: '已经完成整理。',
        toolCalls: [
          ToolCall(
            id: 'tool-1',
            name: 'Read',
            inputJson: '{"file_path":"notes.md"}',
            result: 'ok',
            isDone: true,
          ),
        ],
      );
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: SizedBox(width: 390, child: MessageBubble(message: message)),
          ),
        ),
      );

      expect(find.byKey(const ValueKey('basic-tool-summary')), findsOneWidget);
      expect(find.text('处理步骤已完成'), findsOneWidget);
      expect(find.byType(ToolCardWidget), findsNothing);

      await tester.tap(find.byKey(const ValueKey('basic-tool-summary')));
      await tester.pump();
      expect(find.byType(ToolCardWidget), findsOneWidget);
    },
  );

  testWidgets(
    'streaming tool-only agy bubble surfaces live steps and running tool outside collapsed details',
    (tester) async {
      final message = ChatMessage(
        role: MessageRole.assistant,
        content: '',
        isStreaming: true,
        toolCalls: [
          ToolCall(
            id: 'agy_step_1',
            name: 'update_steps',
            inputJson:
                '{"steps":[{"title":"定位原因","status":"done"},{"title":"执行编译测试","status":"in_progress"}]}',
            result: 'OK',
            isDone: true,
          ),
          ToolCall(
            id: 'agy_step_2',
            name: 'run_command',
            inputJson:
                '{"CommandLine":"cargo test -- agy","toolSummary":"运行 agy 测试"}',
            isDone: false,
          ),
        ],
      );
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: SizedBox(width: 390, child: MessageBubble(message: message)),
          ),
        ),
      );

      expect(find.byKey(const ValueKey('live-steps-card')), findsOneWidget);
      expect(find.text('执行进度 · 1/2'), findsOneWidget);
      expect(find.text('执行编译测试'), findsOneWidget);
      expect(
        find.byKey(const ValueKey('live-running-tool-row')),
        findsOneWidget,
      );
      expect(find.text('run_command · 运行 agy 测试'), findsOneWidget);
    },
  );

  testWidgets(
    'streaming bubble aggregates Claude TaskCreate and TaskUpdate into live-steps-card',
    (tester) async {
      final message = ChatMessage(
        role: MessageRole.assistant,
        content: '正在执行多步修改…',
        isStreaming: true,
        toolCalls: [
          ToolCall(
            id: 'tc_1',
            name: 'TaskCreate',
            inputJson: '{"subject":"定位配置","activeForm":"正在定位配置"}',
            result: 'Task #1 created successfully: 定位配置',
            isDone: true,
          ),
          ToolCall(
            id: 'tc_2',
            name: 'TaskCreate',
            inputJson: '{"subject":"验证步骤卡片","activeForm":"正在验证步骤卡片"}',
            result: 'Task #2 created successfully: 验证步骤卡片',
            isDone: true,
          ),
          ToolCall(
            id: 'tu_1',
            name: 'TaskUpdate',
            inputJson: '{"taskId":"1","status":"completed"}',
            result: 'ok',
            isDone: true,
          ),
          ToolCall(
            id: 'tu_2',
            name: 'TaskUpdate',
            inputJson: '{"taskId":"2","status":"in_progress"}',
            result: 'ok',
            isDone: true,
          ),
        ],
      );
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: SizedBox(width: 390, child: MessageBubble(message: message)),
          ),
        ),
      );

      expect(find.byKey(const ValueKey('live-steps-card')), findsOneWidget);
      expect(find.text('执行进度 · 1/2'), findsOneWidget);
      expect(find.text('定位配置'), findsOneWidget);
      expect(find.text('正在验证步骤卡片'), findsOneWidget);
    },
  );
}
