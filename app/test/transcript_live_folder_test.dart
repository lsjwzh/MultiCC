import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/services/transcript_live_folder.dart';

// TranscriptLiveFolder is the shared live-event folding core (chat-view
// unification I8: one event vocabulary, one folder). These tests pin the
// exact semantics ChatProvider had before the extraction — claude vs codex
// delta channels, tool lifecycle, result attachment — so the delegation is a
// behaviour-preserving refactor, and the task sheet can drive the same folder
// from task_run_stream envelopes.
void main() {
  TranscriptLiveFolder folder({
    SessionCli cli = SessionCli.claude,
    List<ChatMessage>? messages,
    void Function()? onTurnStart,
  }) =>
      TranscriptLiveFolder(
        messages: messages ?? [],
        cliOf: () => cli,
        sessionIdOf: () => 'sess-1',
        onTurnStart: onTurnStart,
      );

  test('messageStart opens one streaming bubble per turn and bumps the turn hook once', () {
    var turns = 0;
    final f = folder(onTurnStart: () => turns++);
    f.messageStart();
    expect(f.messages, hasLength(1));
    expect(f.messages.single.isStreaming, isTrue);
    expect(f.currentMsg, same(f.messages.single));
    // A second messageStart reuses the same bubble — no second turn bump.
    f.messageStart();
    expect(f.messages, hasLength(1));
    expect(turns, 1);
  });

  test('claude engine: part_delta is ignored; content_block_delta streams text', () {
    final f = folder(cli: SessionCli.claude);
    f.partDelta({
      'delta': {'type': 'text', 'text': 'ignored'},
    });
    expect(f.messages, isEmpty);

    f.contentBlockDelta({
      'index': 0,
      'delta': {'type': 'text_delta', 'text': '你好'},
    });
    f.contentBlockDelta({
      'index': 0,
      'delta': {'type': 'text_delta', 'text': '世界'},
    });
    expect(f.messages.single.content, '你好世界');
    expect(f.messages.single.isStreaming, isTrue);
  });

  test('codex engine: part_delta streams text, reasoning into the sidecar, tool args accumulate', () {
    final f = folder(cli: SessionCli.codex);
    f.partDelta({
      'delta': {'type': 'text', 'text': '部分'},
    });
    expect(f.messages.single.content, '部分');

    f.partDelta({
      'delta': {'type': 'reasoning', 'text': '先想'},
    });
    f.partDelta({
      'delta': {'type': 'reasoning', 'text': '再想'},
    });
    final reasoning = f.messages.single.toolCalls.single;
    expect(reasoning.id, 'sidecar-reasoning-sess-1');
    expect(reasoning.name, 'Thinking');
    expect(jsonDecode(reasoning.inputJson)['text'], '先想再想');
    // 实时流给了时钟：第一帧打起点，思考时段可测，不再永远是未知。
    expect(reasoning.startedAt, isNotNull);

    f.partDelta({
      'delta': {
        'type': 'tool',
        'toolId': 'call-1',
        'tool': {'name': 'Bash', 'arguments': '{"cmd":"ls'},
      },
    });
    f.partDelta({
      'delta': {
        'type': 'tool',
        'toolId': 'call-1',
        'tool': {'name': 'Bash', 'arguments': ' -la"}'},
      },
    });
    final tool = f.messages.single.toolCalls.last;
    expect(tool.id, 'call-1');
    expect(tool.name, 'Bash');
    expect(jsonDecode(tool.inputJson), {'cmd': 'ls -la'});
    expect(tool.startedAt, isNotNull);
    // 非思考帧一到就结算思考时段：起点+终点齐了，think 时长可测。
    expect(reasoning.endedAt, isNotNull);
  });

  test('assistant snapshot: claude seeds only an empty bubble; codex appends and owns tool cards', () {
    final claude = folder(cli: SessionCli.claude);
    claude.messageStart();
    claude.assistantSnapshot({
      'content': [
        {'type': 'text', 'text': '第一块'},
      ],
    });
    expect(claude.currentMsg!.content, '第一块');
    // Non-snapshot blocks never overwrite existing claude text.
    claude.assistantSnapshot({
      'content': [
        {'type': 'text', 'text': '后续快照'},
      ],
    });
    expect(claude.currentMsg!.content, '第一块');
    // textSnapshot replaces wholesale.
    claude.assistantSnapshot({
      'textSnapshot': true,
      'content': [
        {'type': 'text', 'text': '权威全文'},
      ],
    });
    expect(claude.currentMsg!.content, '权威全文');

    final codex = folder(cli: SessionCli.codex);
    codex.assistantSnapshot({
      'content': [
        {'type': 'text', 'text': '增量一'},
      ],
    });
    codex.assistantSnapshot({
      'content': [
        {'type': 'text', 'text': '增量二'},
      ],
    });
    expect(codex.currentMsg!.content, '增量一增量二');
    // Tool blocks arrive complete here (no content_block_start on codex).
    codex.assistantSnapshot({
      'content': [
        {
          'type': 'tool_use',
          'id': 't-1',
          'name': 'Read',
          'input': {'path': 'a.dart'},
        },
      ],
    });
    expect(codex.currentMsg!.toolCalls.single.id, 't-1');
    expect(jsonDecode(codex.currentMsg!.toolCalls.single.inputJson), {
      'path': 'a.dart',
    });
    // The authoritative snapshot overwrites the streamed partial input.
    codex.assistantSnapshot({
      'content': [
        {
          'type': 'tool_use',
          'id': 't-1',
          'name': 'Read',
          'input': {'path': 'b.dart'},
        },
      ],
    });
    expect(codex.currentMsg!.toolCalls.single.inputJson, jsonEncode({'path': 'b.dart'}));
  });

  test('content_block_start opens a live tool; the paired tool_result finishes it', () {
    final f = folder();
    // Real streams open the turn first; content_block_start then reuses the
    // bubble (a fresh bubble wipes activeTools by design).
    f.messageStart();
    f.contentBlockStart({
      'index': 1,
      'content_block': {'type': 'tool_use', 'id': 'tu-1', 'name': 'Edit'},
    });
    expect(f.currentMsg!.toolCalls.single.startedAt, isNotNull);
    f.contentBlockDelta({
      'index': 1,
      'delta': {'type': 'input_json_delta', 'partial_json': '{"file":'},
    });
    f.contentBlockDelta({
      'index': 1,
      'delta': {'type': 'input_json_delta', 'partial_json': '"x.dart"}'},
    });
    expect(f.currentMsg!.toolCalls.single.inputJson, '{"file":"x.dart"}');

    f.userToolResult({
      'message': {
        'content': [
          {
            'type': 'tool_result',
            'tool_use_id': 'tu-1',
            'content': [
              {'text': 'done ok'},
            ],
          },
        ],
      },
    });
    final tool = f.currentMsg!.toolCalls.single;
    expect(tool.result, 'done ok');
    expect(tool.isDone, isTrue);
    expect(tool.isError, isFalse);
    expect(tool.endedAt, isNotNull);
  });

  test('result attaches usage + duration, finishStreaming settles the tail and keeps lastAssistantMsg', () {
    final f = folder();
    f.messageStart();
    f.contentBlockDelta({
      'index': 0,
      'delta': {'type': 'text_delta', 'text': '答复'},
    });
    f.attachResultUsage({
      'usage': {'input_tokens': 11, 'output_tokens': 7},
      'durationMs': 1234,
    });
    expect(f.currentMsg!.usage!.inputTokens, 11);
    expect(f.currentMsg!.durationMs, 1234);
    expect(f.currentMsg!.timeline, isNull, reason: 'no timeline in the frame');
    f.attachResultUsage({
      'durationMs': 1234,
      'timeline': {
        'origin': 5,
        'spans': [
          {'k': 'request', 's': 5, 'e': 50},
        ],
      },
    });
    expect(f.currentMsg!.timeline!.origin, 5);
    expect(f.currentMsg!.timeline!.spans.single.kind, 'request');

    f.finishStreaming();
    expect(f.currentMsg, isNull);
    expect(f.lastAssistantMsg, isNotNull);
    expect(f.lastAssistantMsg!.isStreaming, isFalse);
    expect(f.activeTools, isEmpty);
  });

  test('resetTail drops the streaming state without touching history', () {
    final f = folder();
    f.messageStart();
    f.resetTail();
    expect(f.currentMsg, isNull);
    expect(f.activeTools, isEmpty);
    expect(f.messages, hasLength(1), reason: 'the bubble itself stays');
  });
  test(
    'held query boundary separates answers without consuming a newer tail',
    () {
      final f = folder();
      f.assistantSnapshot({
        'content': [
          {'type': 'text', 'text': '第一回答'},
        ],
      });
      final row = <String, dynamic>{
        'id': 'turn:held:1',
        'heldResultId': 'turn:held:1',
        'role': 'assistant',
        'content': '第一回答',
        'usage': {'input_tokens': 3},
      };
      f.heldQueryBoundary(row);
      expect(f.currentMsg, isNull);
      expect(f.messages.single.id, 'turn:held:1');
      expect(f.messages.single.isStreaming, isFalse);
      f.assistantSnapshot({
        'content': [
          {'type': 'text', 'text': '下一回答'},
        ],
      });
      final next = f.currentMsg;
      f.heldQueryBoundary(row);
      expect(f.currentMsg, same(next));
      expect(f.messages, hasLength(2));
      expect(f.currentMsg!.content, '下一回答');
    },
  );

  test(
    'late assistant snapshots after finishStreaming do not open orphan bubbles',
    () {
      final f = folder(cli: SessionCli.claude);
      f.messageStart();
      f.contentBlockStart({
        'index': 0,
        'content_block': {'type': 'tool_use', 'id': 'tu-1', 'name': 'Read'},
      });
      f.contentBlockDelta({
        'index': 1,
        'delta': {'type': 'text_delta', 'text': '已完成回答'},
      });
      f.finishStreaming();
      expect(f.messages, hasLength(1));

      // Late textSnapshot + tool_use replay for the just-finished turn.
      f.assistantSnapshot({
        'textSnapshot': true,
        'content': [
          {'type': 'text', 'text': '已完成回答'},
          {
            'type': 'tool_use',
            'id': 'tu-1',
            'name': 'Read',
            'input': {'path': 'a.dart'},
          },
        ],
      });
      expect(f.messages, hasLength(1));
      expect(f.currentMsg, isNull);

      // Once a new user message lands, an identical reply in the next turn still opens a bubble.
      f.messages.add(ChatMessage(role: MessageRole.user, content: '再来一次'));
      f.assistantSnapshot({
        'textSnapshot': true,
        'content': [
          {'type': 'text', 'text': '已完成回答'},
        ],
      });
      expect(f.messages, hasLength(3));
      expect(f.currentMsg, same(f.messages.last));
    },
  );

  test('assistantSnapshot settles open Thinking cards when a real tool arrives', () {
    final f = folder(cli: SessionCli.opencode);
    f.partDelta({
      'delta': {'type': 'reasoning', 'text': '思考中'},
    });
    final thinking = f.currentMsg!.toolCalls.single;
    expect(thinking.startedAt, isNotNull);
    expect(thinking.endedAt, isNull);

    f.assistantSnapshot({
      'content': [
        {
          'type': 'tool_use',
          'id': 'c-1',
          'name': 'Read',
          'input': {'path': 'a.dart'},
        },
      ],
    });
    expect(thinking.endedAt, isNotNull);
  });

  test('provider_route_event switched discards uncommitted failed attempt bubble', () {
    final f = folder(cli: SessionCli.codebuddy);
    f.assistantSnapshot({
      'content': [
        {'type': 'text', 'text': '429 额度已用尽，请购买加量包'},
      ],
    });
    expect(f.messages, hasLength(1));
    expect(f.currentMsg, isNotNull);

    final discarded = f.onProviderRouteEvent({
      'type': 'provider_route_event',
      'routePhase': 'switched',
      'replayFence': 'none',
    });
    expect(discarded, isTrue);
    expect(f.messages, isEmpty);
    expect(f.currentMsg, isNull);

    // Attempt 2 opens a clean bubble.
    f.assistantSnapshot({
      'content': [
        {'type': 'text', 'text': '已改为每 3 小时清理一次。'},
      ],
    });
    expect(f.messages, hasLength(1));
    expect(f.messages.single.content, '已改为每 3 小时清理一次。');
  });

  test('error result with replayFence=none discards error echo bubble while visible_output keeps real partial text', () {
    final f1 = folder(cli: SessionCli.codebuddy);
    f1.assistantSnapshot({
      'content': [
        {'type': 'text', 'text': '429 额度已用尽'},
      ],
    });
    expect(f1.messages, hasLength(1));
    f1.attachResultUsage({
      'type': 'result',
      'is_error': true,
      'replayFence': 'none',
    });
    f1.finishStreaming();
    expect(f1.messages, isEmpty);

    final f2 = folder(cli: SessionCli.codebuddy);
    f2.assistantSnapshot({
      'content': [
        {'type': 'text', 'text': '先检查一下定时任务配置。'},
      ],
    });
    f2.attachResultUsage({
      'type': 'result',
      'is_error': true,
      'replayFence': 'visible_output',
    });
    f2.finishStreaming();
    expect(f2.messages, hasLength(1));
    expect(f2.messages.single.content, '先检查一下定时任务配置。');
  });
}
