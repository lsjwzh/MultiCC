import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:multicc_app/services/remote_pointer_queue.dart';

void main() {
  test('慢链路中点选、文字、退格、回车与下一次点选严格保序', () async {
    final gate = Completer<void>();
    final sent = <String>[];
    final queue = RemotePointerQueue((body) async {
      sent.add(
        body['op'] == 'pointer'
            ? '指针${body['mask']}'
            : '${body['op']}:${body['text'] ?? body['keys']}',
      );
      if (sent.length == 1) await gate.future;
      return {'ok': true};
    });
    queue.add(1, 10, 20);
    queue.add(0, 10, 20);
    final text = queue.command({'op': 'type', 'text': '你好'});
    final back = queue.command({'op': 'press', 'keys': 'backspace'});
    final enter = queue.command({'op': 'press', 'keys': 'return'});
    queue.add(1, 30, 20);
    queue.add(0, 30, 20);
    gate.complete();
    await Future.wait([text, back, enter]);
    await queue.drained;
    expect(sent, [
      '指针1',
      '指针0',
      'type:你好',
      'press:backspace',
      'press:return',
      '指针1',
      '指针0',
    ]);
  });

  test('失效的旧通道命令不回放，按键释放仍正常发送', () async {
    final gate = Completer<void>();
    var epoch = 0;
    final sent = <Map<String, dynamic>>[];
    final queue = RemotePointerQueue((body) async {
      sent.add(body);
      if (sent.length == 1) await gate.future;
      return {'ok': true};
    });
    queue.add(1, 10, 20);
    final pending = queue.command({
      'op': 'type',
      'text': '旧输入',
    }, isValid: () => epoch == 0);
    queue.add(0, 10, 20);
    epoch++;
    gate.complete();
    expect((await pending)['error'], 'input-cancelled');
    await queue.drained;
    expect(sent.map((r) => r['op']), ['pointer', 'pointer']);
    expect(sent.last['mask'], 0);
  });

  test('命令完成回调立刻追加命令不会卡住队列', () async {
    final sent = <String>[];
    final queue = RemotePointerQueue((body) async {
      sent.add(body['text'] as String);
      return {'ok': true};
    });
    await queue
        .command({'op': 'type', 'text': '甲'})
        .then((_) => queue.command({'op': 'type', 'text': '乙'}));
    expect(sent, ['甲', '乙']);
  });

  test(
    'older Agents retain click and drag controls through the legacy API',
    () async {
      final sent = <Map<String, dynamic>>[];
      final queue = RemotePointerQueue((body) async {
        sent.add(body);
        return body['op'] == 'pointer'
            ? {'ok': false, 'error': 'unknown op: pointer'}
            : {'ok': true};
      });
      queue.add(0, 10, 20);
      queue.add(1, 10, 20);
      queue.add(1, 50, 20);
      queue.add(0, 50, 20);
      await queue.drained;
      expect(sent.map((b) => b['op']), ['pointer', 'drag']);
      expect(sent.last['x'], 10);
      expect(sent.last['x2'], 50);
      queue.add(1, 60, 20);
      queue.add(0, 60, 20);
      await queue.drained;
      expect(sent.last['op'], 'click');
    },
  );

  test(
    'moves arrive before lift; slow HTTP preserves edges and latest motion',
    () async {
      final sent = <Map<String, dynamic>>[];
      final first = Completer<void>();
      final queue = RemotePointerQueue((body) async {
        sent.add(body);
        if (sent.length == 1) await first.future;
        return {'ok': true};
      }, viewer: 'test-viewer');
      queue.add(1, 10, 20);
      expect(
        sent.single['mask'],
        1,
      ); // Still holding: the press is already sent.
      queue.add(1, 30, 20);
      queue.add(1, 40, 20);
      queue.add(1, 50, 20);
      queue.add(0, 50, 20);
      first.complete();
      await queue.drained;
      expect(sent.map((e) => [e['mask'], e['x']]), [
        [1, 10],
        [1, 50],
        [0, 50],
      ]);
      expect(sent.every((e) => e['viewer'] == 'test-viewer'), isTrue);
    },
  );

  test(
    'mods ride on the pointer request and on the legacy click / drag',
    () async {
      final sent = <Map<String, dynamic>>[];
      var rejectPointer = false;
      final queue = RemotePointerQueue((body) async {
        sent.add(body);
        return rejectPointer && body['op'] == 'pointer'
            ? {'ok': false, 'error': 'unknown op: pointer'}
            : {'ok': true};
      });
      queue.add(1, 10, 20, mods: const ['shift', 'cmd']);
      queue.add(0, 10, 20, mods: const ['shift', 'cmd']);
      await queue.drained;
      expect(sent.first['mods'], ['shift', 'cmd']);
      expect(sent.last['mods'], ['shift', 'cmd']);

      // 老 Agent 不认 pointer：退回 click/drag 时修饰键也得带过去。
      rejectPointer = true;
      queue.add(1, 30, 20, mods: const ['ctrl']);
      queue.add(1, 60, 20);
      queue.add(0, 60, 20);
      await queue.drained;
      expect(sent.last['op'], 'drag');
      expect(sent.last['mods'], ['ctrl']);
    },
  );
}
