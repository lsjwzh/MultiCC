import 'package:fake_async/fake_async.dart';
import 'package:flutter_test/flutter_test.dart';

import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/providers/chat_provider.dart';

StagedUserSend _send(String id, {String? entryId}) {
  final s = StagedUserSend(id, 'text-$id');
  s.entryId = entryId;
  return s;
}

void main() {
  group('resolveStagedQueueEvent', () {
    test(
      'immediate admit (queued=false) commits the oldest unbound staged send',
      () {
        final staged = [_send('app-1'), _send('app-2')];
        final verdict = resolveStagedQueueEvent(staged, 'queued', {
          'event': 'queued',
          'queued': false,
          'entryId': 'entry-1',
        });

        expect(verdict.target?.clientMsgId, 'app-1');
        expect(verdict.resolution, StagedResolution.commit);
        expect(verdict.bindEntryId, 'entry-1');
      },
    );

    test(
      'a queued admit (queued=true) keeps the bubble staged and binds its entryId',
      () {
        // 这正是 App-4 的核心：进了 FIFO 的消息不显示气泡，只在队列面板出现。
        final staged = [_send('app-1')];
        final verdict = resolveStagedQueueEvent(staged, 'queued', {
          'event': 'queued',
          'queued': true,
          'entryId': 'entry-1',
          'queuePosition': 2,
        });

        expect(verdict.target?.clientMsgId, 'app-1');
        expect(verdict.resolution, StagedResolution.keep);
        expect(verdict.bindEntryId, 'entry-1');
      },
    );

    test('admit verdicts bind to staged sends in FIFO send order', () {
      // 两条消息先后发送、先后进队列：第一个 admit 绑第一条，第二个绑第二条。
      final staged = [_send('app-1'), _send('app-2')];
      var v = resolveStagedQueueEvent(staged, 'queued', {
        'queued': true,
        'entryId': 'entry-a',
      });
      expect(v.target?.clientMsgId, 'app-1');
      expect(v.bindEntryId, 'entry-a');

      // 模拟 provider 回填 entryId 后，第二条仍未绑定。
      staged[0].entryId = 'entry-a';
      v = resolveStagedQueueEvent(staged, 'queued', {
        'queued': true,
        'entryId': 'entry-b',
      });
      expect(v.target?.clientMsgId, 'app-2');
      expect(v.bindEntryId, 'entry-b');
    });

    test('started commits the staged send whose entryId matches', () {
      final staged = [
        _send('app-1', entryId: 'entry-a'),
        _send('app-2', entryId: 'entry-b'),
      ];
      final verdict = resolveStagedQueueEvent(staged, 'started', {
        'entryId': 'entry-b',
      });

      expect(verdict.target?.clientMsgId, 'app-2');
      expect(verdict.resolution, StagedResolution.commit);
      expect(verdict.bindEntryId, isNull);
    });

    test('queued_cancelled discards the matching staged send', () {
      // 用户在队列面板取消：这条消息既不执行也不显示，直接丢弃暂存。
      final staged = [_send('app-1', entryId: 'entry-a')];
      final verdict = resolveStagedQueueEvent(staged, 'queued_cancelled', {
        'entryId': 'entry-a',
      });

      expect(verdict.target?.clientMsgId, 'app-1');
      expect(verdict.resolution, StagedResolution.discard);
    });

    test(
      'started / cancelled with an unknown entryId leave staged sends untouched',
      () {
        final staged = [_send('app-1', entryId: 'entry-a')];

        var verdict = resolveStagedQueueEvent(staged, 'started', {
          'entryId': 'entry-other',
        });
        expect(verdict.target, isNull);
        expect(verdict.resolution, StagedResolution.keep);

        verdict = resolveStagedQueueEvent(staged, 'queued_cancelled', {
          'entryId': 'entry-other',
        });
        expect(verdict.target, isNull);
        expect(verdict.resolution, StagedResolution.keep);
      },
    );

    test('snapshot and other events never touch staged sends', () {
      final staged = [_send('app-1')];
      for (final event in ['snapshot', 'frozen', 'assessing', 'weird']) {
        final verdict = resolveStagedQueueEvent(staged, event, {
          'entryId': 'x',
        });
        expect(verdict.resolution, StagedResolution.keep);
        expect(verdict.target, isNull);
      }
    });

    test(
      'a replayed queued event (same entryId) never re-binds another staged send',
      () {
        // 重放幂等：entry-a 已绑 app-1，重复的 queued 事件不能绑到 app-2 上。
        final staged = [_send('app-1', entryId: 'entry-a'), _send('app-2')];
        final verdict = resolveStagedQueueEvent(staged, 'queued', {
          'queued': true,
          'entryId': 'entry-a',
        });
        expect(verdict.target, isNull);
        expect(verdict.resolution, StagedResolution.keep);
      },
    );
  });

  group('StagedSendTracker (FIFO verdict timing semantics)', () {
    // 每个用例都跑在 FakeAsync 里：真实 Timer 被接管，可以精确推过 4 秒兜底。
    StagedSendTracker _tracker(List<String> committed) =>
        StagedSendTracker(onCommit: (s) => committed.add(s.clientMsgId));

    test(
      'queued:true cancels the fallback — no bubble even after 10s (the bug)',
      () {
        fakeAsync((async) {
          final committed = <String>[];
          final t = _tracker(committed);
          t.stage('app-1', 'hello');
          t.reconcile('queued', {'queued': true, 'entryId': 'entry-a'});
          async.elapse(const Duration(seconds: 10));
          // 修复点：权威 queued 裁决后，兜底定时器绝不能把队列消息画进对话区。
          expect(committed, isEmpty);
          // 仍在等 started，且已封死。
          expect(t.pending.single.clientMsgId, 'app-1');
          expect(t.pending.single.entryId, 'entry-a');
          expect(t.pending.single.queuedVerdict, isTrue);
          expect(t.pending.single.fallbackTimer, isNull);
        });
      },
    );

    test(
      'queued:false commits immediately, without waiting for the fallback',
      () {
        fakeAsync((async) {
          final committed = <String>[];
          final t = _tracker(committed);
          t.stage('app-1', 'run now');
          t.reconcile('queued', {'queued': false, 'entryId': 'entry-1'});
          expect(committed, ['app-1']);
          expect(t.pending, isEmpty);
          async.elapse(const Duration(seconds: 10));
          expect(committed, ['app-1']); // 不重复
        });
      },
    );

    test(
      'pre-FIFO admission progress commits the exact client message once',
      () {
        fakeAsync((async) {
          final committed = <String>[];
          final t = _tracker(committed);
          t.stage('app-1', 'first');
          t.stage('app-2', 'second');
          expect(t.commitByClientMsgId('app-2'), isTrue);
          expect(t.commitByClientMsgId('app-2'), isFalse);
          expect(committed, ['app-2']);
          expect(t.pending.single.clientMsgId, 'app-1');
          async.elapse(const Duration(seconds: 10));
          expect(committed, ['app-2', 'app-1']);
        });
      },
    );

    test(
      'a later scheduler event cannot cross-bind after early progress commit',
      () {
        fakeAsync((async) {
          final committed = <String>[];
          final t = _tracker(committed);
          t.stage('app-1', 'first');
          t.stage('app-2', 'second');
          expect(t.commitByClientMsgId('app-1'), isTrue);
          t.reconcile('queued', {
            'queued': true,
            'entryId': 'entry-a',
            'clientMsgId': 'app-1',
          });
          expect(t.pending.single.clientMsgId, 'app-2');
          expect(t.pending.single.entryId, isNull);
          t.reconcile('queued', {
            'queued': true,
            'entryId': 'entry-b',
            'clientMsgId': 'app-2',
          });
          expect(t.pending.single.entryId, 'entry-b');
        });
      },
    );

    test(
      'queued:true → started commits exactly once; duplicate started is a no-op',
      () {
        fakeAsync((async) {
          final committed = <String>[];
          final t = _tracker(committed);
          t.stage('app-1', 'queued msg');
          t.reconcile('queued', {'queued': true, 'entryId': 'entry-a'});
          async.elapse(const Duration(seconds: 10)); // 兜底窗口早已超时
          expect(committed, isEmpty);
          t.reconcile('started', {'entryId': 'entry-a'});
          expect(committed, ['app-1']); // 此时且仅此时回填
          t.reconcile('started', {'entryId': 'entry-a'}); // WS 重放
          t.reconcile('claimed', {'entryId': 'entry-a'});
          expect(committed, ['app-1']);
          expect(t.pending, isEmpty);
        });
      },
    );

    test(
      'queued:true → started commits by clientMsgId fallback & queued:false after queued:true commits',
      () {
        fakeAsync((async) {
          final committed = <String>[];
          final t = _tracker(committed);
          t.stage('app-1', 'queued msg');
          t.reconcile('queued', {
            'queued': true,
            'entryId': 'entry-a',
            'clientMsgId': 'app-1',
          });
          async.elapse(const Duration(seconds: 10));
          expect(committed, isEmpty);
          // Fallback by clientMsgId when entryId is omitted.
          t.reconcile('started', {'clientMsgId': 'app-1'});
          expect(committed, ['app-1']);

          t.stage('app-2', 'frozen then immediate');
          t.reconcile('queued', {
            'queued': true,
            'entryId': 'entry-b',
            'clientMsgId': 'app-2',
          });
          t.reconcile('queued', {
            'queued': false,
            'entryId': 'entry-b',
            'clientMsgId': 'app-2',
          });
          expect(committed, ['app-1', 'app-2']);
        });
      },
    );

    test('queued:true → queued_cancelled never enters the transcript', () {
      fakeAsync((async) {
        final committed = <String>[];
        final t = _tracker(committed);
        t.stage('app-1', 'cancelled msg');
        t.reconcile('queued', {'queued': true, 'entryId': 'entry-a'});
        t.reconcile('queued_cancelled', {'entryId': 'entry-a'});
        expect(t.pending, isEmpty);
        async.elapse(const Duration(seconds: 10));
        expect(committed, isEmpty);
      });
    });

    test(
      'with no verdict at all, the original disconnect fallback still commits',
      () {
        fakeAsync((async) {
          final committed = <String>[];
          final t = _tracker(committed);
          t.stage('app-1', 'lost socket');
          async.elapse(const Duration(milliseconds: 3900));
          expect(committed, isEmpty); // 兜底窗口内
          async.elapse(const Duration(milliseconds: 200));
          expect(committed, ['app-1']); // 4s 到点乐观显示
        });
      },
    );

    test('two sends — first queued, second immediate — never cross-bind', () {
      fakeAsync((async) {
        final committed = <String>[];
        final t = _tracker(committed);
        t.stage('app-1', 'first (will queue)');
        t.stage('app-2', 'second (immediate)');
        t.reconcile('queued', {
          'queued': true,
          'entryId': 'entry-a',
        }); // → app-1 隐藏
        t.reconcile('queued', {
          'queued': false,
          'entryId': 'entry-b',
        }); // → app-2 立即
        expect(committed, ['app-2']);
        t.reconcile('started', {'entryId': 'entry-a'}); // app-1 开始执行
        expect(committed, ['app-2', 'app-1']);
        expect(t.pending, isEmpty);
        async.elapse(const Duration(seconds: 10));
        expect(committed, ['app-2', 'app-1']); // 无兜底复画
      });
    });

    test(
      'a replayed queued verdict for a bound entryId never binds the next staged send',
      () {
        fakeAsync((async) {
          final committed = <String>[];
          final t = _tracker(committed);
          t.stage('app-1', 'one');
          t.stage('app-2', 'two');
          t.reconcile('queued', {
            'queued': true,
            'entryId': 'entry-a',
          }); // 绑 app-1
          t.reconcile('queued', {'queued': true, 'entryId': 'entry-a'}); // 重放
          expect(t.pending[1].entryId, isNull); // app-2 未被串绑
          t.reconcile('queued', {'queued': true, 'entryId': 'entry-b'}); // 真裁决
          expect(t.pending[1].entryId, 'entry-b');
          t.reconcile('started', {'entryId': 'entry-b'});
          expect(committed, ['app-2']);
        });
      },
    );

    test(
      'clear() cancels every fallback timer (dispose / authoritative rebuild)',
      () {
        fakeAsync((async) {
          final committed = <String>[];
          final t = _tracker(committed);
          t.stage('app-1', 'a');
          t.stage('app-2', 'b');
          t.clear();
          expect(t.pending, isEmpty);
          async.elapse(const Duration(seconds: 10));
          expect(committed, isEmpty);
        });
      },
    );
  });

  group('userBubbleInsertIndex (assistant never renders above its question)', () {
    test('a late staged commit inserts BEFORE the streaming assistant bubble', () {
      // 复现截图场景：queued:false 帧丢失/迟到，message_start 先把流式助手
      // 气泡 append 到列表尾，4s 兜底或迟到裁决此刻才 commit 用户气泡。
      final history = [
        ChatMessage(role: MessageRole.user, content: 'q1'),
        ChatMessage(role: MessageRole.assistant, content: 'a1'),
      ];
      final live = ChatMessage(
        role: MessageRole.assistant,
        content: '',
        isStreaming: true,
      );
      final messages = [...history, live];
      final idx = userBubbleInsertIndex(messages, live);
      messages.insert(idx, ChatMessage(role: MessageRole.user, content: 'q2'));
      expect(idx, 2);
      expect(messages[2].role, MessageRole.user, reason: '问题必须插在回答之前');
      expect(identical(messages[3], live), isTrue, reason: '流式助手气泡仍在最后');
      expect(messages.length, 4);
    });

    test('no streaming tail appends at the chronological end', () {
      final messages = [
        ChatMessage(role: MessageRole.user, content: 'q1'),
        ChatMessage(role: MessageRole.assistant, content: 'a1'),
      ];
      expect(userBubbleInsertIndex(messages, null), 2);
    });

    test('a tail missing from the list (defensive) still appends at the end', () {
      final messages = [ChatMessage(role: MessageRole.user, content: 'q1')];
      final orphan = ChatMessage(role: MessageRole.assistant, isStreaming: true);
      expect(userBubbleInsertIndex(messages, orphan), 1);
    });
  });

  test(
    'admission progress maps every server state to a stable localized key',
    () {
      expect(
        admissionProgressI18nKey({'state': 'waiting'}),
        'admissionMemoryWaiting',
      );
      expect(
        admissionProgressI18nKey({'state': 'ready'}),
        'admissionMemoryReady',
      );
      expect(
        admissionProgressI18nKey({
          'state': 'skipped',
          'reason': 'memory_distill_failed',
        }),
        'admissionMemoryFailed',
      );
      expect(
        admissionProgressI18nKey({'state': 'skipped'}),
        'admissionMemorySkipped',
      );
      expect(admissionProgressI18nKey({'state': 'failed'}), isNull);
    },
  );

  test('admission progress exposes only a bounded single-line safe detail', () {
    expect(
      admissionProgressDetail({'rootCause': 'HTTP 502\nBad Gateway'}),
      'HTTP 502 Bad Gateway',
    );
    expect(
      admissionProgressDetail({'code': 'scheduler_not_ready'}),
      'scheduler_not_ready',
    );
    expect(admissionProgressDetail({'rootCause': '   '}), isNull);
    expect(
      admissionProgressDetail({
        'rootCause': List.filled(300, 'x').join(),
      })!.length,
      240,
    );
  });

  group('queued message edit sync in StagedSendTracker', () {
    test(
      'snapshot items[].text updates staged text before started commits it',
      () {
        fakeAsync((async) {
          final committed = <({String id, String text})>[];
          final t = StagedSendTracker(
            onCommit: (s) => committed.add((id: s.clientMsgId, text: s.text)),
          );
          t.stage('app-1', 'original');
          t.reconcile('queued', {
            'queued': true,
            'entryId': 'entry-a',
            'clientMsgId': 'app-1',
            'items': [
              {
                'entryId': 'entry-a',
                'clientMsgId': 'app-1',
                'text': 'original',
              },
            ],
          });
          // Match by entryId.
          t.reconcile('snapshot', {
            'items': [
              {'entryId': 'entry-a', 'text': 'edited by entryId'},
            ],
          });
          expect(t.pending.single.text, 'edited by entryId');

          // Match by clientMsgId.
          t.reconcile('snapshot', {
            'items': [
              {'clientMsgId': 'app-1', 'text': 'edited by clientMsgId'},
            ],
          });
          expect(t.pending.single.text, 'edited by clientMsgId');

          t.reconcile('started', {'entryId': 'entry-a'});
          expect(committed, [(id: 'app-1', text: 'edited by clientMsgId')]);
        });
      },
    );

    test(
      'claimed and started carrying authoritative message commit edited text without snapshot',
      () {
        fakeAsync((async) {
          final committed = <({String id, String text})>[];
          final t = StagedSendTracker(
            onCommit: (s) => committed.add((id: s.clientMsgId, text: s.text)),
          );
          t.stage('app-1', 'original-1');
          t.reconcile('queued', {
            'queued': true,
            'entryId': 'entry-1',
            'clientMsgId': 'app-1',
          });
          t.reconcile('claimed', {
            'entryId': 'entry-1',
            'clientMsgId': 'app-1',
            'message': 'edited-on-claimed',
          });

          t.stage('app-2', 'original-2');
          t.reconcile('queued', {
            'queued': true,
            'entryId': 'entry-2',
            'clientMsgId': 'app-2',
          });
          t.reconcile('started', {
            'entryId': 'entry-2',
            'clientMsgId': 'app-2',
            'message': 'edited-on-started',
          });

          expect(committed, [
            (id: 'app-1', text: 'edited-on-claimed'),
            (id: 'app-2', text: 'edited-on-started'),
          ]);
        });
      },
    );

    test('queued_edited updates staged text and keeps it staged until started', () {
      fakeAsync((async) {
        final committed = <({String id, String text})>[];
        final t = StagedSendTracker(
          onCommit: (s) => committed.add((id: s.clientMsgId, text: s.text)),
        );
        t.stage('app-1', 'original');
        t.reconcile('queued', {
          'queued': true,
          'entryId': 'entry-a',
          'clientMsgId': 'app-1',
        });
        t.reconcile('queued_edited', {
          'entryId': 'entry-a',
          'text': 'edited via event',
        });
        expect(committed, isEmpty);
        expect(t.pending.single.text, 'edited via event');
        expect(t.pending.single.queuedVerdict, isTrue);

        // Fallback stays cancelled after queued_edited.
        async.elapse(const Duration(seconds: 10));
        expect(committed, isEmpty);

        t.reconcile('started', {'entryId': 'entry-a'});
        expect(committed, [(id: 'app-1', text: 'edited via event')]);
      });
    });

    test('updateText(entryId: ...) updates staged text before started', () {
      fakeAsync((async) {
        final committed = <({String id, String text})>[];
        final t = StagedSendTracker(
          onCommit: (s) => committed.add((id: s.clientMsgId, text: s.text)),
        );
        t.stage('app-1', 'original');
        t.reconcile('queued', {
          'queued': true,
          'entryId': 'entry-a',
          'clientMsgId': 'app-1',
        });
        t.updateText(entryId: 'entry-a', text: 'edited locally');
        expect(t.pending.single.text, 'edited locally');
        t.reconcile('started', {'entryId': 'entry-a'});
        expect(committed, [(id: 'app-1', text: 'edited locally')]);
      });
    });

    test(
      'commitByClientMsgId applies authoritative text and protects unedited long messages from 20k preview truncation',
      () {
        final committed = <({String id, String text})>[];
        final t = StagedSendTracker(
          onCommit: (s) => committed.add((id: s.clientMsgId, text: s.text)),
        );

        // Long unedited message (>20,000 chars) should NOT be truncated by its own 20k preview.
        final longOriginal = List.filled(20500, 'a').join();
        final prefix20k = longOriginal.substring(0, 20000);
        t.stage('app-long', longOriginal);
        expect(
          t.commitByClientMsgId('app-long', text: prefix20k, isPreview: true),
          isTrue,
        );
        expect(committed.last.text.length, 20500);

        // Edited 20k preview (does not match original prefix) SHOULD replace staged text.
        final editedLongPreview = 'X${prefix20k.substring(1)}';
        t.stage('app-long-edited', longOriginal);
        expect(
          t.commitByClientMsgId(
            'app-long-edited',
            text: editedLongPreview,
            isPreview: true,
          ),
          isTrue,
        );
        expect(committed.last.text, editedLongPreview);

        // Non-preview authoritative text always replaces staged text.
        t.stage('app-auth', 'original');
        expect(
          t.commitByClientMsgId('app-auth', text: 'authoritative'),
          isTrue,
        );
        expect(committed.last.text, 'authoritative');
      },
    );
  });
}
