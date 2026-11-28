import 'dart:convert' show JsonEncoder;

import 'package:flutter_test/flutter_test.dart';

import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/models/tool_input_view.dart';
import 'package:multicc_app/widgets/tool_card.dart';

// Mirrors the web fixture in tests/test-chat-history-view.js ("typed tool
// input renders by tool name" + "tool duration is shown only when start and
// settle are measured"). Same cases, same expected strings — a drift between
// the Dart mirror and the web renderer fails its own suite.

void main() {
  group('renderToolInput (mirrors web renderToolInput)', () {
    String inputFor(String name, Map<String, dynamic> input) =>
        renderToolInput(name, input);

    test('per-type shapes match the web byte-for-byte', () {
      expect(inputFor('Bash', {'command': 'ls -la'}), r'$ ls -la');
      expect(inputFor('Read', {'file_path': '/a/b.ts'}), '/a/b.ts');
      expect(
        inputFor('Read', {'file_path': '/a', 'offset': 10, 'limit': 5}),
        '/a\n(offset: 10, limit: 5)',
      );
      expect(
        inputFor('Grep', {'pattern': 'foo', 'path': 'src', 'include': '*.js'}),
        '/foo/  src --include=*.js',
      );
      expect(
        inputFor('Glob', {'pattern': '**/*.md', 'path': 'docs'}),
        '**/*.md\nin docs',
      );
      expect(
        inputFor('WebFetch', {'url': 'http://x', 'prompt': 'sum'}),
        'http://x\nsum',
      );
      expect(
        inputFor('Edit', {'file_path': '/a', 'old_string': 'x', 'new_string': 'y'}),
        '/a\n--- old\nx\n+++ new\ny',
      );
      expect(
        inputFor('Write', {'file_path': '/a', 'content': 'hi'}),
        '/a\nhi',
      );
      expect(
        inputFor('Agent', {'description': 'find bugs', 'prompt': 'go'}),
        'find bugs\ngo',
      );
    });

    test('MultiEdit renders one diff block per edit', () {
      final out = inputFor('MultiEdit', {
        'file_path': '/a',
        'edits': [
          {'old_string': 'x', 'new_string': 'y'},
          {'old_string': 'p', 'new_string': 'q'},
        ],
      });
      expect(
        out,
        '/a\n--- edit 1 old\nx\n+++ edit 1 new\ny'
        '\n--- edit 2 old\np\n+++ edit 2 new\nq',
      );
    });

    test('unknown tool name falls back to pretty JSON', () {
      expect(
        inputFor('MysteryTool', {'a': 1}),
        const JsonEncoder.withIndent('  ').convert({'a': 1}),
      );
    });

    test('markup in content stays text', () {
      expect(inputFor('Bash', {'command': '<b>hi</b>'}), r'$ <b>hi</b>');
      expect(
        inputFor('Write', {'file_path': '/a', 'content': '<img onerror=boom>'}),
        '/a\n<img onerror=boom>',
      );
    });

    test('null / unparsable input degrades, never throws', () {
      expect(renderToolInput('Bash', null), r'$ ');
      expect(renderToolInput(null, {'a': 1}).isNotEmpty, true);
    });
  });

  group('humanizeToolDuration (mirrors web humanizeDuration)', () {
    test('measured spans render as in the web', () {
      expect(humanizeToolDuration(0), '0ms');
      expect(humanizeToolDuration(120), '120ms');
      expect(humanizeToolDuration(1500), '1.5s');
      expect(humanizeToolDuration(9400), '9.4s');
      expect(humanizeToolDuration(12345), '12s');
      expect(humanizeToolDuration(75000), '1m 15s');
      expect(humanizeToolDuration(120000), '2m');
    });

    test('unmeasurable spans return empty — never fabricate 0ms', () {
      expect(humanizeToolDuration(null), '');
      expect(humanizeToolDuration(-5), '');
    });
  });

  group('ToolCall.durationMs provenance', () {
    ToolCall tool({int? s, int? e}) => ToolCall(
      id: 't',
      name: 'Bash',
      startedAt: s,
      endedAt: e,
      isDone: true,
    );

    test('measured when both stamps exist', () {
      expect(tool(s: 1000, e: 2500).durationMs, 1500);
    });

    test('unknown (null) when a stamp is missing', () {
      expect(tool(s: 1000).durationMs, isNull);
      expect(tool(e: 2500).durationMs, isNull);
      expect(tool().durationMs, isNull);
    });

    test('clock skew degrades to unknown, not a negative span', () {
      expect(tool(s: 9000, e: 1000).durationMs, isNull);
    });

    test('parsedInput now really parses (was a stub returning {})', () {
      final tc = ToolCall(
        id: 't',
        name: 'Bash',
        inputJson: '{"command":"pwd"}',
      );
      expect(tc.description, 'pwd');
    });
  });

  group('history replay parses server-stamped tools (ChatMessage.fromHistory)', () {
    ChatMessage replay(List<Map<String, dynamic>> tools) => ChatMessage.fromHistory({
      'role': 'assistant',
      'content': 'hi',
      'tools': tools,
    });

    test('stamped tools replay as measured, with real JSON input', () {
      final msg = replay([
        {
          'id': 't1', 'name': 'Bash', 'input': {'command': 'pwd'},
          'result': 'ok', 'is_error': false,
          'startedAt': 1000, 'endedAt': 2500,
        },
        {
          'id': 't2', 'name': 'Read', 'input': {'file_path': '/a'},
          'result': 'x', 'is_error': true,
        },
      ]);
      final t1 = msg.toolCalls[0];
      expect(t1.durationMs, 1500);
      expect(toolDescriptionFor(t1), 'done · 1.5s');
      // input is JSON-encoded (not Dart toString "{command: pwd}"), so the
      // typed preview and description work on replay.
      expect(t1.description, 'pwd');
      // A tool persisted before stamping stays unknown — bare label.
      final t2 = msg.toolCalls[1];
      expect(t2.durationMs, isNull);
      expect(toolDescriptionFor(t2), 'failed');
    });
  });

  group('Antigravity (agy) PascalCase tool inputs and update_steps', () {
    test('renderToolInput and ToolCall.description match Web formatting', () {
      expect(
        renderToolInput('run_command', {
          'CommandLine': 'cargo test -- agy',
          'toolSummary': '运行 agy 单测',
        }),
        r'$ cargo test -- agy',
      );
      expect(
        renderToolInput('read_file', {
          'Path': '/repo/src/a.rs',
          'StartLine': 10,
          'EndLine': 40,
        }),
        '/repo/src/a.rs\n(lines: 10-40)',
      );
      expect(
        renderToolInput('edit_file', {
          'Path': '/repo/src/a.rs',
          'Target': 'old',
          'Replacement': 'new',
        }),
        '/repo/src/a.rs\n--- old\nold\n+++ new\nnew',
      );
      expect(
        renderToolInput('update_steps', {
          'steps': [
            {'title': '排查', 'status': 'done'},
            {'title': '修复', 'status': 'in_progress'},
          ],
        }),
        '[✓] 排查\n[▶] 修复',
      );

      final runCmd = ToolCall(
        id: 'agy_1',
        name: 'run_command',
        inputJson: '{"CommandLine":"cargo test","toolSummary":"运行单测"}',
      );
      expect(runCmd.description, '运行单测');

      final readFile = ToolCall(
        id: 'agy_2',
        name: 'read_file',
        inputJson: '{"Path":"/repo/src/a.rs"}',
      );
      expect(readFile.description, '/repo/src/a.rs');

      final stepsTool = ToolCall(
        id: 'agy_3',
        name: 'update_steps',
        inputJson:
            '{"steps":[{"title":"排查","status":"done"},{"title":"修复","status":"in_progress"}]}',
      );
      expect(stepsTool.description, '1/2 · 修复');
    });

    test('Codex update_plan, OpenCode todowrite, and Claude TaskCreate/TaskUpdate normalize identically', () {
      final codexSteps = extractLatestStepsFromSnapshots([
        (
          name: 'update_plan',
          input: {
            'plan': [
              {'step': '读取协议', 'status': 'completed'},
              {'step': '补齐事件', 'status': 'inProgress'},
              {'step': '运行验证', 'status': 'pending'},
            ],
          },
          result: 'OK',
        ),
      ]);
      expect(codexSteps?.length, 3);
      expect(codexSteps?[0].status, 'done');
      expect(codexSteps?[1].status, 'in_progress');
      expect(codexSteps?[1].title, '补齐事件');

      final claudeSteps = extractLatestStepsFromSnapshots([
        (
          name: 'TaskCreate',
          input: {'subject': '排查原因', 'activeForm': '正在排查原因'},
          result: 'Task #1 created successfully: 排查原因',
        ),
        (
          name: 'TaskCreate',
          input: {'subject': '编写单测', 'activeForm': '正在编写单测'},
          result: 'Task #2 created successfully: 编写单测',
        ),
        (
          name: 'TaskUpdate',
          input: {'taskId': '1', 'status': 'completed'},
          result: 'Updated task #1',
        ),
        (
          name: 'TaskUpdate',
          input: {'taskId': '2', 'status': 'in_progress'},
          result: 'Updated task #2',
        ),
      ]);
      expect(claudeSteps?.length, 2);
      expect(claudeSteps?[0].title, '排查原因');
      expect(claudeSteps?[0].status, 'done');
      expect(claudeSteps?[1].title, '正在编写单测');
      expect(claudeSteps?[1].status, 'in_progress');

      final lowerTodo = ToolCall(
        id: 'oc_1',
        name: 'todowrite',
        inputJson:
            '{"todos":[{"content":"检查","status":"completed"},{"content":"重构","activeForm":"正在重构","status":"in_progress"}]}',
      );
      expect(lowerTodo.description, '1/2 · 正在重构');
    });
  });
}
