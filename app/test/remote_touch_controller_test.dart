import 'dart:ui' show Offset, Rect, Size;

import 'package:fake_async/fake_async.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:multicc_app/services/remote_touch_controller.dart';

class _Rig {
  _Rig({RemoteTouchMode mode = RemoteTouchMode.direct}) {
    c =
        RemoteTouchController(
            onPointer: (m, x, y) => events.add((m, x, y)),
            onHold: () => holds++,
            onPan: pans.add,
            onPinch: (ratio, previous, center) => pinches.add(ratio),
            moveInterval: Duration.zero,
          )
          ..mode = mode
          ..display = const Size(400, 200)
          ..source = const Size(800, 400);
  }
  late final RemoteTouchController c;
  final events = <(int, int, int)>[];
  final pans = <Offset>[];
  final pinches = <double>[];
  int holds = 0, time = 0;
  Duration get now => Duration(milliseconds: time += 16);
  void down(int id, double x, double y) =>
      c.down(id, Offset(x, y), Offset(x, y), now);
  void move(int id, double x, double y) =>
      c.move(id, Offset(x, y), Offset(x, y), now);
  void up(int id, double x, double y) =>
      c.up(id, Offset(x, y), Offset(x, y), now);
}

void main() {
  for (final scale in [1.0, 2.0, 6.0]) {
    test('触控 $scale 倍直接滑动只移动视野，停顿不转成长按', () {
      fakeAsync((clock) {
        final r = _Rig();
        r.c.viewScale = scale;
        r.down(1, 100, 50);
        r.move(1, 140, 60);
        clock.elapse(const Duration(seconds: 1));
        r.move(1, 160, 60);
        r.up(1, 160, 60);
        expect(r.events, isEmpty);
        expect(r.holds, 0);
        expect(r.pans, [const Offset(40, 10), const Offset(20, 0)]);
        r.c.reset();
      });
    });
    test('触控 $scale 倍双指平行滑动滚动远端，落点固定在开始重心', () {
      final r = _Rig();
      r.c.viewScale = scale;
      r.down(1, 80, 50);
      r.down(2, 120, 50);
      for (var y = 54.0; y <= 90; y += 4) {
        r.move(1, 80, y);
        r.move(2, 120, y);
      }
      expect(r.events.where((e) => e.$1 == 8), everyElement((8, 200, 100)));
      expect(r.events, isNotEmpty);
      expect(r.pinches, isEmpty);
      expect(r.pans, isEmpty);
      r.up(1, 80, 90);
      r.move(2, 140, 90);
      r.up(2, 140, 90);
      expect(r.events.where((e) => e.$1 == 1), isEmpty);
      r.c.reset();
    });
  }

  for (final reversed in [false, true]) {
    test('上下排列的双指平移不被事件顺序误判：$reversed', () {
      final r = _Rig();
      r.down(1, 100, 50);
      r.down(2, 100, 100);
      if (reversed) {
        r.move(2, 100, 130);
        r.move(1, 100, 80);
      } else {
        r.move(1, 100, 80);
        r.move(2, 100, 130);
      }
      expect(r.pinches, isEmpty);
      expect(r.events.where((e) => e.$1 == 8), isNotEmpty);
      r.up(1, 100, 80);
      r.up(2, 100, 130);
      r.c.reset();
    });
  }
  test('双指剩一指时再加入新手指不能重启缩放或滚动', () {
    final r = _Rig();
    r.down(1, 100, 50);
    r.down(2, 140, 50);
    r.move(1, 80, 50);
    r.move(2, 160, 50);
    r.up(1, 80, 50);
    final count = r.pinches.length;
    r.down(3, 100, 50);
    r.move(3, 80, 50);
    r.move(2, 180, 50);
    expect(r.pinches.length, count);
    expect(r.events, isEmpty);
    r.c.reset();
  });

  test('轻点和连续两次轻点发送远端单击，不发送提前 hover', () {
    final r = _Rig();
    r.down(1, 100, 50);
    expect(r.events, isEmpty);
    r.up(1, 100, 50);
    r.down(2, 100, 50);
    r.up(2, 100, 50);
    expect(r.events, [
      (1, 200, 100),
      (0, 200, 100),
      (1, 200, 100),
      (0, 200, 100),
    ]);
    r.c.reset();
  });

  test('trackpad 长按只给提示，随后移动按下；抬起立即释放，无自动续拖', () {
    fakeAsync((clock) {
      final r = _Rig(mode: RemoteTouchMode.trackpad);
      r.down(1, 100, 50);
      clock.elapse(const Duration(milliseconds: 259));
      expect(r.holds, 0);
      clock.elapse(const Duration(milliseconds: 1));
      expect(r.holds, 1);
      expect(r.c.dragReady, isTrue);
      expect(r.events, isEmpty);
      r.move(1, 130, 50);
      expect(r.events.first, (1, 400, 200));
      expect(r.c.dragging, isTrue);
      r.up(1, 140, 50);
      expect(r.events.last.$1, 0);
      expect(r.c.dragging, isFalse);
      final count = r.events.length;
      clock.elapse(const Duration(seconds: 4));
      expect(r.events.length, count);
      r.c.reset();
    });
  });

  test('direct 长按进入瞄准模式，滑动不按左键，松手在最终瞄准点单击', () {
    fakeAsync((clock) {
      final r = _Rig(mode: RemoteTouchMode.direct);
      r.down(1, 100, 50);
      clock.elapse(const Duration(milliseconds: 259));
      expect(r.holds, 0);
      clock.elapse(const Duration(milliseconds: 1));
      expect(r.holds, 1);
      expect(r.c.aiming, isTrue);
      expect(r.c.dragReady, isFalse);
      expect(r.c.dragging, isFalse);
      r.move(1, 130, 70);
      expect(r.c.aiming, isTrue);
      expect(r.c.dragging, isFalse);
      expect(r.events, isEmpty);
      r.up(1, 140, 75);
      expect(r.c.aiming, isFalse);
      expect(r.events, [(1, 280, 150), (0, 280, 150)]);
      r.c.reset();
    });
  });

  test('direct 瞄准中第二指落下取消瞄准不点击', () {
    fakeAsync((clock) {
      final r = _Rig(mode: RemoteTouchMode.direct);
      r.down(1, 100, 50);
      clock.elapse(const Duration(milliseconds: 300));
      expect(r.c.aiming, isTrue);
      r.down(2, 160, 50);
      expect(r.c.aiming, isFalse);
      r.move(1, 120, 60);
      r.up(1, 120, 60);
      r.up(2, 160, 50);
      expect(r.events, isEmpty);
      r.c.reset();
    });
  });

  test('direct 双击第二下按住滑动直接左键拖动，松手释放', () {
    fakeAsync((clock) {
      final r = _Rig(mode: RemoteTouchMode.direct);
      r.down(1, 100, 50);
      clock.elapse(const Duration(milliseconds: 60));
      r.up(1, 100, 50);
      expect(r.events, [(1, 200, 100), (0, 200, 100)]);
      r.events.clear();
      clock.elapse(const Duration(milliseconds: 120));
      r.down(2, 102, 52);
      r.move(2, 140, 52);
      expect(r.c.dragging, isTrue);
      expect(r.c.aiming, isFalse);
      expect(r.events.first, (1, 204, 104));
      expect(r.events.last.$1, 1);
      r.up(2, 150, 52);
      expect(r.c.dragging, isFalse);
      expect(r.events.last, (0, 300, 104));
      r.c.reset();
    });
  });

  test('direct 快速双击仍触发两次正常单击', () {
    fakeAsync((clock) {
      final r = _Rig(mode: RemoteTouchMode.direct);
      r.down(1, 100, 50);
      clock.elapse(const Duration(milliseconds: 50));
      r.up(1, 100, 50);
      clock.elapse(const Duration(milliseconds: 100));
      r.down(2, 101, 51);
      clock.elapse(const Duration(milliseconds: 50));
      r.up(2, 101, 51);
      expect(r.events, [
        (1, 200, 100),
        (0, 200, 100),
        (1, 202, 102),
        (0, 202, 102),
      ]);
      expect(r.c.dragging, isFalse);
      r.c.reset();
    });
  });

  test('direct 双指轻点在第一根手指位置触发右键', () {
    final r = _Rig(mode: RemoteTouchMode.direct);
    r.down(1, 100, 50);
    r.down(2, 180, 90);
    r.up(1, 100, 50);
    r.up(2, 180, 90);
    expect(r.events, [(4, 200, 100), (0, 200, 100)]);
    r.c.reset();
  });

  test('direct 双指轻点超过 tapMax 后不触发右键', () {
    final r = _Rig(mode: RemoteTouchMode.direct);
    r.c.down(1, const Offset(100, 50), const Offset(100, 50), Duration.zero);
    r.c.down(2, const Offset(180, 90), const Offset(180, 90), const Duration(milliseconds: 20));
    r.c.up(1, const Offset(100, 50), const Offset(100, 50), const Duration(milliseconds: 350));
    r.c.up(2, const Offset(180, 90), const Offset(180, 90), const Duration(milliseconds: 360));
    expect(r.events, isEmpty);
    r.c.reset();
  });

  test('direct 一次性 rightOnce 配合长按放大瞄准松手发送右键并复位', () {
    fakeAsync((clock) {
      var used = 0;
      final events = <(int, int, int)>[];
      final c = RemoteTouchController(
        onPointer: (m, x, y) => events.add((m, x, y)),
        onRightUsed: () => used++,
        moveInterval: Duration.zero,
      )
        ..mode = RemoteTouchMode.direct
        ..display = const Size(400, 200)
        ..source = const Size(800, 400)
        ..rightOnce = true;
      c.down(1, const Offset(100, 50), const Offset(100, 50), Duration.zero);
      clock.elapse(const Duration(milliseconds: 300));
      expect(c.aiming, isTrue);
      c.move(1, const Offset(130, 70), const Offset(130, 70), const Duration(milliseconds: 320));
      expect(events, isEmpty);
      c.up(1, const Offset(140, 75), const Offset(140, 75), const Duration(milliseconds: 340));
      expect(events, [(4, 280, 150), (0, 280, 150)]);
      expect(c.rightOnce, isFalse);
      expect(used, 1);
      c.reset();
    });
  });

  test('direct 显式 directDrag 模式单指直接左键拖动，松手自动复原', () {
    var used = 0;
    final r = _Rig(mode: RemoteTouchMode.direct);
    final c = RemoteTouchController(
      onPointer: (m, x, y) => r.events.add((m, x, y)),
      onDirectDragUsed: () => used++,
      moveInterval: Duration.zero,
    )
      ..mode = RemoteTouchMode.direct
      ..display = const Size(400, 200)
      ..source = const Size(800, 400)
      ..directDrag = true;
    c.down(1, const Offset(100, 50), const Offset(100, 50), const Duration(milliseconds: 16));
    c.move(1, const Offset(110, 50), const Offset(110, 50), const Duration(milliseconds: 32));
    expect(c.dragging, isTrue);
    expect(c.aiming, isFalse);
    expect(r.events.first, (1, 200, 100));
    c.up(1, const Offset(130, 50), const Offset(130, 50), const Duration(milliseconds: 48));
    expect(c.dragging, isFalse);
    expect(c.directDrag, isFalse);
    expect(used, 1);
    expect(r.events.last, (0, 260, 100));
    c.reset();
  });

  for (final mode in RemoteTouchMode.values) {
    test('$mode 按住不动抬起点击（瞄准），取消不点击', () {
      fakeAsync((clock) {
        final r = _Rig(mode: mode);
        if (mode == RemoteTouchMode.trackpad) {
          r.c.seedCursor(const Offset(400, 200));
        }
        r.down(1, 100, 50);
        clock.elapse(const Duration(milliseconds: 400));
        expect(
          mode == RemoteTouchMode.direct ? r.c.aiming : r.c.dragReady,
          isTrue,
        );
        r.up(1, 100, 50);
        final expected = mode == RemoteTouchMode.direct
            ? [(1, 200, 100), (0, 200, 100)]
            : [(1, 400, 200), (0, 400, 200)];
        expect(r.events, expected);
        r.events.clear();
        r.down(2, 100, 50);
        clock.elapse(const Duration(milliseconds: 400));
        r.c.cancel(2);
        clock.elapse(const Duration(seconds: 1));
        expect(r.events, isEmpty);
        r.c.reset();
      });
    });
    test('$mode 捏合锁定且剩余单指不点击、不移动', () {
      final r = _Rig(mode: mode);
      r.down(1, 100, 80);
      r.down(2, 140, 80);
      r.move(1, 80, 80);
      r.move(2, 160, 80);
      expect(r.pinches, isNotEmpty);
      expect(r.events, isEmpty);
      r.up(1, 80, 80);
      final count = r.pinches.length;
      r.move(2, 180, 120);
      r.up(2, 180, 120);
      expect(r.events, isEmpty);
      expect(r.pinches.length, count);
      r.c.reset();
    });
    test('$mode 拖动中第二指加入先释放，等全抬起再开始新手势', () {
      fakeAsync((clock) {
        final r = _Rig(mode: mode);
        if (mode == RemoteTouchMode.direct) {
          r.c.directDrag = true;
        }
        r.down(1, 100, 50);
        if (mode == RemoteTouchMode.trackpad) {
          clock.elapse(const Duration(milliseconds: 400));
        }
        r.move(1, 130, 50);
        r.down(2, 180, 50);
        expect(r.events.last.$1, 0);
        final count = r.events.length;
        r.move(1, 90, 50);
        r.move(2, 220, 50);
        r.up(2, 220, 50);
        r.up(1, 90, 50);
        expect(r.events.length, count);
        expect(r.pinches, isEmpty);
        r.c.reset();
      });
    });
  }

  test('黑边开始的触控不能进入远端，双指包含黑边只能本地查看', () {
    fakeAsync((clock) {
      final r = _Rig();
      r.down(1, 100, -10);
      clock.elapse(const Duration(seconds: 1));
      r.move(1, 100, 30);
      r.up(1, 100, 30);
      expect(r.holds, 0);
      expect(r.events, isEmpty);
      expect(r.pans, isNotEmpty);
      r.down(1, 100, -10);
      r.down(2, 140, 20);
      r.move(1, 100, 60);
      r.move(2, 140, 90);
      r.up(1, 100, 60);
      r.up(2, 140, 90);
      expect(r.events, isEmpty);
      expect(r.pinches, isNotEmpty);
      r.c.reset();
    });
  });

  test('第三指或 cancel 中断双指，后续动作不重新激活', () {
    final r = _Rig();
    r.down(1, 100, 50);
    r.down(2, 140, 50);
    r.down(3, 200, 50);
    r.up(3, 200, 50);
    r.move(1, 80, 50);
    r.move(2, 180, 50);
    expect(r.pinches, isEmpty);
    expect(r.events, isEmpty);
    r.c.cancel(1);
    r.up(2, 180, 50);
    r.c.reset();
  });

  test('只看模式可平移捏合，不发送远端输入', () {
    fakeAsync((clock) {
      final r = _Rig();
      r.c.inputEnabled = false;
      r.down(1, 100, 50);
      clock.elapse(const Duration(seconds: 1));
      r.move(1, 120, 60);
      r.up(1, 120, 60);
      r.down(1, 100, 50);
      r.down(2, 140, 50);
      r.move(1, 80, 50);
      clock.elapse(const Duration(milliseconds: 24));
      r.up(1, 80, 50);
      r.up(2, 140, 50);
      expect(r.events, isEmpty);
      expect(r.pans, isNotEmpty);
      expect(r.pinches, isNotEmpty);
      r.c.reset();
    });
  });

  test('鼠标模式黑边可相对移动，光标可越过可见边缘但不能越出桌面', () {
    final r = _Rig(mode: RemoteTouchMode.trackpad);
    r.c.visible = const Rect.fromLTWH(0, 0, 300, 200);
    r.c.seedCursor(const Offset(200, 100));
    r.down(1, -10, -10);
    r.move(1, 1000, 30);
    r.up(1, 1000, 30);
    expect(r.events.every((e) => e.$1 == 0), isTrue);
    expect(r.c.cursor.dx, 799);
    r.c.reset();
  });

  test('显式左键可与另一指移动组合；抬指保持，按钮释放才结束', () {
    final r = _Rig(mode: RemoteTouchMode.trackpad);
    r.c.holdLeft(true);
    r.down(1, 100, 50);
    r.move(1, 130, 50);
    r.up(1, 130, 50);
    expect(r.c.dragging, isTrue);
    expect(r.events.every((e) => e.$1 == 1), isTrue);
    r.c.holdLeft(false);
    expect(r.events.last.$1, 0);
    expect(r.c.dragging, isFalse);
    r.c.reset();
  });

  test('reset 释放锁和所有计时器，旧触摸不会复活', () {
    fakeAsync((clock) {
      final r = _Rig(mode: RemoteTouchMode.trackpad);
      r.c.holdLeft(true);
      r.down(1, 100, 50);
      r.move(1, 130, 50);
      r.c.reset();
      expect(r.events.last.$1, 0);
      final count = r.events.length;
      r.move(1, 150, 50);
      r.up(1, 150, 50);
      clock.elapse(const Duration(seconds: 10));
      expect(r.events.length, count);
      expect(r.c.active, isFalse);
    });
  });

  test('长拖动心跳维持左键，cancel 立即释放并停止心跳', () {
    fakeAsync((clock) {
      final r = _Rig();
      r.c.directDrag = true;
      r.down(1, 100, 50);
      r.move(1, 130, 50);
      r.events.clear();
      clock.elapse(const Duration(seconds: 3));
      expect(r.events, [(1, 260, 100)]);
      r.c.cancel(1);
      expect(r.events.last, (0, 260, 100));
      final count = r.events.length;
      clock.elapse(const Duration(seconds: 6));
      expect(r.events.length, count);
      r.c.reset();
    });
  });

  test('右键按钮、一次性右键和滚轮都在明确位置执行', () {
    final r = _Rig(mode: RemoteTouchMode.trackpad);
    r.c.seedCursor(const Offset(300, 120));
    r.c.clickRight();
    expect(r.events, [(4, 300, 120), (0, 300, 120)]);
    r.events.clear();
    r.c.scrollBy(50);
    expect(r.events, [
      (8, 300, 120),
      (0, 300, 120),
      (8, 300, 120),
      (0, 300, 120),
    ]);
    r.c.endScroll();
    r.events.clear();
    r.c.rightOnce = true;
    r.down(1, 10, 10);
    r.up(1, 10, 10);
    expect(r.events.first.$1, 4);
    expect(r.c.rightOnce, isFalse);
    r.c.reset();
  });

  test('节流不会吞掉最终移动和抬键边沿', () {
    fakeAsync((clock) {
      final events = <(int, int, int)>[];
      final c =
          RemoteTouchController(
              onPointer: (m, x, y) => events.add((m, x, y)),
              moveInterval: const Duration(milliseconds: 50),
            )
            ..display = const Size(400, 200)
            ..source = const Size(800, 400)
            ..directDrag = true;
      c.down(1, const Offset(100, 50), const Offset(100, 50), Duration.zero);
      c.move(
        1,
        const Offset(120, 50),
        const Offset(120, 50),
        const Duration(milliseconds: 410),
      );
      c.move(
        1,
        const Offset(140, 50),
        const Offset(140, 50),
        const Duration(milliseconds: 415),
      );
      c.up(
        1,
        const Offset(150, 50),
        const Offset(150, 50),
        const Duration(milliseconds: 416),
      );
      expect(events[events.length - 2], (1, 300, 100));
      expect(events.last, (0, 300, 100));
      c.reset();
    });
  });

  test('12px 拇指轻微抖动仍识别为点击，不误判成滑动', () {
    final r = _Rig();
    r.down(1, 100, 50);
    r.move(1, 112, 50);
    r.up(1, 112, 50);
    expect(r.pans, isEmpty);
    expect(r.events, [(1, 200, 100), (0, 200, 100)]);
    r.c.reset();
  });

  test('双指间距很小时捏合缩放被平滑钳制，不会单帧跳变 2 倍', () {
    final r = _Rig();
    r.down(1, 100, 80);
    r.down(2, 124, 80);
    r.move(1, 88, 80);
    r.move(2, 136, 80);
    expect(r.pinches, isNotEmpty);
    expect(r.pinches.first, greaterThan(1.0));
    expect(r.pinches.first, lessThanOrEqualTo(1.22));
    r.up(1, 88, 80);
    r.up(2, 136, 80);
    r.c.reset();
  });

  test('鼠标模式时间戳扎堆不引起光标跳变，sensitivity 按比例缩放位移', () {
    final r = _Rig(mode: RemoteTouchMode.trackpad);
    r.c.seedCursor(const Offset(200, 100));
    r.c.down(1, const Offset(100, 50), const Offset(100, 50), Duration.zero);
    r.c.move(
      1,
      const Offset(116, 50),
      const Offset(116, 50),
      const Duration(milliseconds: 50),
    );
    final beforeBunch = r.c.cursor.dx;
    // 0.5ms 扎堆事件不应触发极限加速
    r.c.move(
      1,
      const Offset(118, 50),
      const Offset(118, 50),
      const Duration(microseconds: 50500),
    );
    expect(r.c.cursor.dx - beforeBunch, closeTo(4.0, 0.2));
    r.c.up(
      1,
      const Offset(118, 50),
      const Offset(118, 50),
      const Duration(milliseconds: 60),
    );

    double measureStep(double sens) {
      r.c.sensitivity = sens;
      r.c.seedCursor(const Offset(200, 100));
      r.c.down(2, const Offset(100, 50), const Offset(100, 50), Duration.zero);
      r.c.move(
        2,
        const Offset(116, 50),
        const Offset(116, 50),
        const Duration(milliseconds: 50),
      );
      final start = r.c.cursor.dx;
      r.c.move(
        2,
        const Offset(126, 50),
        const Offset(126, 50),
        const Duration(milliseconds: 100),
      );
      final moved = r.c.cursor.dx - start;
      r.c.up(
        2,
        const Offset(126, 50),
        const Offset(126, 50),
        const Duration(milliseconds: 110),
      );
      return moved;
    }

    final slow = measureStep(0.5);
    final fast = measureStep(1.5);
    expect(slow, closeTo(10.0, 0.2));
    expect(fast, closeTo(30.0, 0.2));
    r.c.reset();
  });
}
