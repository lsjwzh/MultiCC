import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:multicc_app/services/remote_ime_controller.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/screens/remote_screen_screen.dart';
import 'package:multicc_app/services/remote_screen_rfb.dart' show RfbKeysyms;
import 'package:multicc_app/services/remote_screen_service.dart';
import 'package:multicc_app/services/remote_screen_region.dart';
import 'package:multicc_app/services/remote_screen_source.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:shared_preferences/shared_preferences.dart';

class _Source with ScreenInputMixin implements ScreenSource {
  _Source([this.width = 400, this.height = 300])
    : framebuffer = Uint8List(width * height * 4);
  final events = <List<int>>[];
  @override
  final int width;
  @override
  final int height;
  @override
  Uint8List framebuffer;
  @override
  void sendInput(Uint8List bytes) => events.add(bytes.toList());
}

class _Service extends RemoteScreenService {
  _Service(
    SettingsService settings, {
    this.fallback = false,
    int width = 400,
    int height = 300,
  }) : input = _Source(width, height),
       super(settings: settings);
  final bool fallback;
  final requests = <Map<String, dynamic>>[];
  final _Source input;
  final frames = StreamController<void>.broadcast();
  final modes = StreamController<void>.broadcast();
  int connects = 0;
  Completer<void>? pointerGate;
  Completer<void>? scrollGate;
  Completer<void>? typeGate;
  bool failType = false;
  @override
  ScreenSource? get source => fallback ? null : input;
  @override
  Stream<void> get onFrame => frames.stream;
  @override
  Stream<void> get onModeChange => modes.stream;
  @override
  Future<bool?> supportsRemoteScreen() async => true;
  @override
  Future<Map<String, dynamic>> agentPermissions() async => {
    'ok': true,
    'applicable': true,
    'accessibility': true,
    'screenRecording': true,
  };
  @override
  Future<Map<String, dynamic>> wakeScreen({bool request = false}) async => {};
  @override
  Future<Map<String, dynamic>> inputOp(Map<String, dynamic> body) async {
    requests.add(body);
    if (body['op'] == 'pointer' && body['mask'] == 1 && pointerGate != null) {
      await pointerGate!.future;
    }
    if (body['op'] == 'type' && typeGate != null) await typeGate!.future;
    if (body['op'] == 'type' && failType) {
      return {'ok': false, 'error': 'agent-unreachable'};
    }
    if (body['op'] == 'scroll' && scrollGate != null) {
      await scrollGate!.future;
    }
    return {'ok': true};
  }

  @override
  void connectLive() {
    connects++;
    mode = fallback ? RemoteScreenMode.fallback : RemoteScreenMode.live;
    if (fallback) {
      fallbackWidth = 1000;
      fallbackHeight = 700;
      viewRegion = const ScreenRegion(200, 100, 400, 300);
      fallbackJpeg = base64Decode(
        'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgYGD4DwABBAEAX+XDSwAAAABJRU5ErkJggg==',
      );
    }
    frames.add(null);
  }

  @override
  void dispose() {
    unawaited(frames.close());
    unawaited(modes.close());
    super.dispose();
  }
}

Future<_Service> _openLive(
  WidgetTester tester, {
  int width = 400,
  int height = 300,
  bool pod = false,
}) async {
  SharedPreferences.setMockInitialValues({
    'remote_screen_seen': true,
    'remote_screen_pod': pod,
  });
  final settings = await SettingsService.getInstance();
  final service = _Service(settings, width: width, height: height);
  await tester.pumpWidget(
    MaterialApp(
      home: RemoteScreenScreen(
        settings: settings,
        service: service,
        initialControl: true,
      ),
    ),
  );
  await tester.pump();
  // 原生首帧解码完成时间取决于测试机负载，不用固定延时猜测。
  for (
    var i = 0;
    i < 100 && find.byType(InteractiveViewer).evaluate().isEmpty;
    i++
  ) {
    await tester.runAsync(
      () => Future<void>.delayed(const Duration(milliseconds: 10)),
    );
    await tester.pump();
  }
  expect(find.byType(InteractiveViewer), findsOneWidget, reason: '首帧应完成解码');
  return service;
}

/// 键位和修饰键位于电脑键盘页；输入法页只接收系统 IME。
Future<void> openKeys(WidgetTester tester) async {
  if (find.byKey(const ValueKey('rs-rail-handle')).evaluate().isNotEmpty) {
    await tester.tap(find.byKey(const ValueKey('rs-rail-handle')));
    await tester.pump();
  }
  await tester.tap(find.byKey(const ValueKey('rs-rail-keys')));
  await tester.pumpAndSettle();
  await tester.tap(find.byKey(const ValueKey('rs-computer-tab')));
  await tester.pumpAndSettle();
}

Future<void> closeKeys(WidgetTester tester) async {
  await tester.tap(find.byKey(const ValueKey('rs-key-close')));
  await tester.pumpAndSettle();
}

void main() {
  // The status bar strings come from the dictionary; without it only keys show.
  setUpAll(() {
    TestWidgetsFlutterBinding.ensureInitialized();
    I18n.init('zh');
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
          const MethodChannel('com.llfbandit.record/messages'),
          (call) async => null,
        );
  });

  testWidgets(
    'JPEG crop drag sends logical input continuously before finger lift',
    (tester) async {
      SharedPreferences.setMockInitialValues({'remote_screen_seen': true});
      final settings = await SettingsService.getInstance();
      final service = _Service(settings, fallback: true);
      await tester.pumpWidget(
        MaterialApp(
          home: RemoteScreenScreen(
            settings: settings,
            service: service,
            initialControl: true,
          ),
        ),
      );
      await tester.pump();
      await tester.tap(find.byKey(const ValueKey('rs-direct-drag')));
      await tester.pump();
      final stage = find.byType(InteractiveViewer);
      final gesture = await tester.startGesture(tester.getCenter(stage));
      await gesture.moveBy(const Offset(30, 0));
      await tester.pump(const Duration(milliseconds: 16));
      final held = service.requests
          .where((r) => r['op'] == 'pointer' && r['mask'] == 1)
          .toList();
      expect(held.length, greaterThanOrEqualTo(2));
      expect(held.first['x'], closeTo(400, 1));
      expect(held.first['y'], closeTo(250, 1));
      expect(held.last['x'], greaterThan(held.first['x'] as int));
      await gesture.up();
      await tester.pump();
      expect(service.requests.last['mask'], 0);
      expect(service.requests.where((r) => r['op'] == 'drag'), isEmpty);
      await tester.pumpWidget(const SizedBox());
      await tester.pump();
    },
  );

  testWidgets('长按拖选遇第二指先释放，全部抬起后才接受新缩放', (tester) async {
    final service = await _openLive(tester);
    final stage = find.byType(InteractiveViewer);
    final transform = tester
        .widget<InteractiveViewer>(stage)
        .transformationController!;
    transform.value = Matrix4.identity()..scale(2.0);
    await tester.pump();
    final before = transform.value.clone();
    final center = tester.getCenter(stage);
    await tester.tap(find.byKey(const ValueKey('rs-direct-drag')));
    await tester.pump();
    final first = await tester.startGesture(
      center - const Offset(60, 0),
      pointer: 1,
    );
    await first.moveBy(const Offset(25, 0));
    await tester.pump(const Duration(milliseconds: 16));
    expect(
      _pointers(service.input).where((p) => p.$1 == 1).length,
      greaterThanOrEqualTo(2),
    );
    final second = await tester.startGesture(
      center + const Offset(60, 0),
      pointer: 2,
    );
    expect(_pointers(service.input).last.$1, 0);
    final count = service.input.events.length;
    await first.moveBy(const Offset(-25, 0));
    await second.moveBy(const Offset(35, 0));
    await second.up();
    await first.moveBy(const Offset(20, 0));
    await first.up();
    await tester.pump();
    expect(service.input.events.length, count);
    expect(transform.value, before);
    final a = await tester.startGesture(
      center - const Offset(40, 0),
      pointer: 3,
    );
    final b = await tester.startGesture(
      center + const Offset(40, 0),
      pointer: 4,
    );
    await a.moveBy(const Offset(-30, 0));
    await b.moveBy(const Offset(30, 0));
    await a.up();
    await b.up();
    await tester.pump();
    expect(transform.value.getMaxScaleOnAxis(), greaterThan(2));
    expect(service.input.events.length, count);
    await tester.pumpWidget(const SizedBox());
    await tester.pump();
  });

  testWidgets('the floating pad moves the cursor without touching the view', (
    tester,
  ) async {
    final service = await _openLive(tester, pod: true);
    final stage = find.byType(InteractiveViewer);
    final transform = tester
        .widget<InteractiveViewer>(stage)
        .transformationController!;
    final pad = find.byKey(const ValueKey('rs-pod-pad'));
    expect(pad, findsOneWidget);
    service.input.events.clear();
    final g = await tester.startGesture(tester.getCenter(pad));
    for (var i = 0; i < 5; i++) {
      await g.moveBy(const Offset(10, 4));
      await tester.pump(const Duration(milliseconds: 16));
    }
    await g.up();
    await tester.pumpAndSettle();
    // 画面宽度刚好铺满：clamp 曾经在 -0.0 上抛过 ArgumentError。
    expect(tester.takeException(), isNull);
    expect(transform.value, Matrix4.identity());
    final hovers = service.input.events.where((e) => e[0] == 5 && e[1] == 0);
    expect(hovers.length, greaterThanOrEqualTo(3));
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets(
    'a view moved outside the gesture callbacks is re-centred at 100%',
    (tester) async {
      await _openLive(tester);
      final transform = tester
          .widget<InteractiveViewer>(find.byType(InteractiveViewer))
          .transformationController!;
      // What InteractiveViewer's post-release inertia does: write the matrix directly.
      transform.value = Matrix4.translationValues(31, 68, 0);
      await tester.pump();
      expect(transform.value, Matrix4.identity());
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(seconds: 1));
    },
  );

  testWidgets('放大后单指滑动只平移视野，抬手不继续漂移', (tester) async {
    final service = await _openLive(tester);
    final stage = find.byType(InteractiveViewer);
    final transform = tester
        .widget<InteractiveViewer>(stage)
        .transformationController!;
    // Zoom with a real pinch, the way a user gets into the zoomed state.
    final center = tester.getCenter(stage);
    final a = await tester.startGesture(
      center - const Offset(20, 0),
      pointer: 7,
    );
    final b = await tester.startGesture(
      center + const Offset(20, 0),
      pointer: 8,
    );
    for (var i = 0; i < 6; i++) {
      await a.moveBy(const Offset(-10, 0));
      await b.moveBy(const Offset(10, 0));
      await tester.pump(const Duration(milliseconds: 16));
    }
    await tester.pump(const Duration(milliseconds: 200));
    await a.up();
    await b.up();
    await tester.pumpAndSettle();
    expect(transform.value.getMaxScaleOnAxis(), greaterThan(1.5));
    service.input.events.clear();
    final before = transform.value.clone();
    await tester.flingFrom(
      tester.getCenter(stage),
      const Offset(-120, 0),
      2000,
    );
    await tester.pumpAndSettle();
    expect(transform.value, isNot(before));
    expect(service.input.events, isEmpty);
    final stopped = transform.value.clone();
    await tester.pump(const Duration(seconds: 1));
    expect(transform.value, stopped);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('放大后双指平行滑动仍是远端滚动', (tester) async {
    final service = await _openLive(tester);
    final stage = find.byType(InteractiveViewer);
    final transform = tester
        .widget<InteractiveViewer>(stage)
        .transformationController!;
    transform.value = Matrix4.identity()..scale(2.0);
    await tester.pump();
    final before = transform.value.clone();
    service.input.events.clear();
    final center = tester.getCenter(stage);
    final a = await tester.startGesture(
      center - const Offset(40, 0),
      pointer: 11,
    );
    final b = await tester.startGesture(
      center + const Offset(40, 0),
      pointer: 12,
    );
    // Small alternating steps, like real touch reports: a 15px first step
    // would read as a pinch and never reach the scroll decision.
    for (var i = 0; i < 30; i++) {
      await a.moveBy(const Offset(0, 3));
      await b.moveBy(const Offset(0, 3));
      await tester.pump(const Duration(milliseconds: 8));
    }
    await a.up();
    await b.up();
    await tester.pumpAndSettle();
    expect(transform.value, before);
    expect(_pointers(service.input).where((p) => p.$1 == 8), isNotEmpty);
    expect(_pointers(service.input).where((p) => p.$1 == 1), isEmpty);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('鼠标光标越过可见边缘时视野跟随，坐标不超出桌面', (tester) async {
    final service = await _openLive(tester, pod: true);
    final stage = find.byType(InteractiveViewer);
    final transform = tester
        .widget<InteractiveViewer>(stage)
        .transformationController!;
    transform.value = Matrix4.identity()..scale(2.0);
    await tester.pump();
    final before = transform.value.clone();
    service.input.events.clear();
    final pad = find.byKey(const ValueKey('rs-pod-pad'));
    final g = await tester.startGesture(tester.getCenter(pad));
    for (var i = 0; i < 12; i++) {
      await g.moveBy(const Offset(30, 0));
      await tester.pump(const Duration(milliseconds: 16));
    }
    await g.up();
    await tester.pumpAndSettle();
    expect(
      transform.value.getTranslation().x,
      lessThan(before.getTranslation().x),
    );
    final moves = _pointers(service.input);
    expect(moves, isNotEmpty);
    expect(
      moves.every(
        (p) => p.$1 == 0 && p.$2 >= 0 && p.$2 < 400 && p.$3 >= 0 && p.$3 < 300,
      ),
      isTrue,
    );
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  // A frozen picture used to keep showing its last fps reading, which read as
  // "my taps are not getting through" while they were. The status bar now says
  // how old the picture is.
  final frameAge = RegExp(r'(最近一帧|Last frame) (\d+)');
  String? ageShown(WidgetTester tester) {
    for (final w in tester.widgetList<Text>(find.byType(Text))) {
      final m = frameAge.firstMatch(w.data ?? '');
      if (m != null) return m.group(2);
    }
    return null;
  }

  testWidgets(
    'a still picture reports its age after 10s; a new frame clears it',
    (tester) async {
      final service = await _openLive(tester);
      await tester.pump(const Duration(seconds: 9));
      expect(
        ageShown(tester),
        isNull,
        reason: 'healthy still screens stay quiet',
      );
      await tester.pump(const Duration(seconds: 1));
      expect(ageShown(tester), '10');
      service.frames.add(null);
      await tester.pump();
      // Image decoding finishes asynchronously; wait for the actual frame
      // rather than assuming a fixed real-time delay is enough under CI load.
      for (var i = 0; i < 40 && ageShown(tester) != null; i++) {
        await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 25)),
        );
        await tester.pump();
      }
      expect(ageShown(tester), isNull);
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(seconds: 1));
    },
  );

  testWidgets(
    'back from another app the stream reconnects; a notification-shade glance does not',
    (tester) async {
      final service = await _openLive(tester);
      final before = service.connects;
      expect(before, greaterThan(0));
      final binding = tester.binding;
      // A glance at the notification shade: inactive only, never paused.
      binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await tester.pump();
      expect(service.connects, before);
      // Off to GitHub Mobile to approve a sign-in, then back.
      for (final s in [
        AppLifecycleState.inactive,
        AppLifecycleState.hidden,
        AppLifecycleState.paused,
      ]) {
        binding.handleAppLifecycleStateChanged(s);
      }
      await tester.pump();
      expect(service.connects, before, reason: 'nothing happens while away');
      for (final s in [
        AppLifecycleState.hidden,
        AppLifecycleState.inactive,
        AppLifecycleState.resumed,
      ]) {
        binding.handleAppLifecycleStateChanged(s);
      }
      await tester.pump();
      expect(service.connects, before + 1);
      // The reconnect pushes a frame; let its real image decode finish.
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 30)),
      );
      await tester.pump();
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(seconds: 1));
    },
  );

  testWidgets(
    'an automatic reconnect keeps the zoom; switching to the JPEG fallback resets it',
    (tester) async {
      final service = await _openLive(tester);
      final transform = tester
          .widget<InteractiveViewer>(find.byType(InteractiveViewer))
          .transformationController!;
      transform.value = Matrix4.identity()..scale(2.0);
      await tester.pump();
      for (final m in [RemoteScreenMode.connecting, RemoteScreenMode.live]) {
        service.mode = m;
        service.modes.add(null);
        await tester.pump();
      }
      expect(transform.value.getMaxScaleOnAxis(), closeTo(2.0, 1e-9));
      service.mode = RemoteScreenMode.fallback;
      service.modes.add(null);
      await tester.pump();
      expect(transform.value.getMaxScaleOnAxis(), closeTo(1.0, 1e-9));
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(seconds: 1));
    },
  );

  testWidgets('input with no new frame flags the picture after 7s, in amber', (
    tester,
  ) async {
    await _openLive(tester);
    final stage = find.byType(InteractiveViewer);
    await tester.tap(stage);
    await tester.pump(const Duration(seconds: 6));
    expect(ageShown(tester), isNull);
    await tester.pump(const Duration(seconds: 1));
    expect(ageShown(tester), '7');
    final status = tester
        .widgetList<Text>(find.byType(Text))
        .firstWhere((w) => frameAge.hasMatch(w.data ?? ''));
    expect(status.style?.color, const Color(0xFFe0b45a));
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('reconnecting from live keeps last frame visible instead of black screen', (
    tester,
  ) async {
    final service = await _openLive(tester);
    service.mode = RemoteScreenMode.connecting;
    service.modes.add(null);
    await tester.pump();
    expect(find.byType(InteractiveViewer), findsOneWidget);
    expect(find.text('正在取第一帧…'), findsOneWidget);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('触控模式长按滑动只移动放大取景器，松手在最终位置单击；显式拖动不弹放大取景器', (tester) async {
    final service = await _openLive(tester);
    final stage = find.byType(InteractiveViewer);
    final center = tester.getCenter(stage);
    service.input.events.clear();

    // Long-press and slide: aims without dragging, loupe visible.
    final g1 = await tester.startGesture(center - const Offset(40, 0), pointer: 10);
    await tester.pump(const Duration(milliseconds: 320));
    await g1.moveBy(const Offset(50, 20));
    await tester.pump(const Duration(milliseconds: 16));
    expect(find.text('移动准星，松手点击'), findsOneWidget);
    expect(
      find.descendant(
        of: find.byType(RemoteScreenScreen),
        matching: find.byWidgetPredicate(
          (w) => w is CustomPaint && w.size == const Size(96, 96),
        ),
      ),
      findsOneWidget,
    );
    expect(_pointers(service.input), isEmpty);
    await g1.up();
    await tester.pump();
    final clicks = _pointers(service.input);
    expect(clicks.map((e) => e.$1).toList(), [1, 0]);
    expect(clicks.first.$2, greaterThan(200));

    // Explicit direct drag: sends mask=1 immediately, no loupe.
    service.input.events.clear();
    await tester.tap(find.byKey(const ValueKey('rs-direct-drag')));
    await tester.pump();
    expect(find.text('拖动中'), findsOneWidget);
    final g2 = await tester.startGesture(center, pointer: 11);
    await g2.moveBy(const Offset(40, 0));
    await tester.pump(const Duration(milliseconds: 16));
    expect(_pointers(service.input).first.$1, 1);
    expect(
      find.descendant(
        of: find.byType(RemoteScreenScreen),
        matching: find.byWidgetPredicate(
          (w) => w is CustomPaint && w.size == const Size(96, 96),
        ),
      ),
      findsNothing,
    );
    await g2.up();
    await tester.pump();
    expect(_pointers(service.input).last.$1, 0);
    expect(find.text('拖动'), findsOneWidget);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('触控模式双指轻点在第一根手指位置右击；底部右键按钮支持点选与放大瞄准右击', (tester) async {
    final service = await _openLive(tester);
    final stage = find.byType(InteractiveViewer);
    final center = tester.getCenter(stage);
    final p1 = center - const Offset(50, 0);
    final p2 = center + const Offset(50, 0);

    // Baseline single tap at p1 to capture exact mapped source coordinates.
    service.input.events.clear();
    await tester.tapAt(p1);
    await tester.pump();
    final ref = _pointers(service.input).first;
    expect(ref.$1, 1);

    // Two-finger tap: right-click lands at first finger (p1), not midpoint.
    service.input.events.clear();
    final f1 = await tester.startGesture(p1, pointer: 20);
    final f2 = await tester.startGesture(p2, pointer: 21);
    await tester.pump(const Duration(milliseconds: 40));
    await f1.up();
    await f2.up();
    await tester.pump();
    expect(_pointers(service.input), [(4, ref.$2, ref.$3), (0, ref.$2, ref.$3)]);

    // Mutual exclusion with rs-direct-drag, then magnifier-aim right-click.
    await tester.tap(find.byKey(const ValueKey('rs-direct-drag')));
    await tester.pump();
    expect(find.text('拖动中'), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey('rs-direct-right')));
    await tester.pump();
    expect(find.text('拖动中'), findsNothing);
    expect(find.text('待右击'), findsOneWidget);

    service.input.events.clear();
    final aim = await tester.startGesture(p1, pointer: 22);
    await tester.pump(const Duration(milliseconds: 320));
    await aim.moveBy(const Offset(40, 10));
    await tester.pump(const Duration(milliseconds: 16));
    expect(_pointers(service.input), isEmpty);
    await aim.up();
    await tester.pump();
    final rightAim = _pointers(service.input);
    expect(rightAim.map((e) => e.$1).toList(), [4, 0]);
    expect(rightAim.first.$2, greaterThan(ref.$2));
    expect(find.text('待右击'), findsNothing);
    expect(find.text('右键'), findsOneWidget);

    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('a zoomed pad drag auto-pans along with the virtual cursor', (
    tester,
  ) async {
    final service = await _openLive(tester, pod: true);
    final stage = find.byType(InteractiveViewer);
    final transform = tester
        .widget<InteractiveViewer>(stage)
        .transformationController!;
    transform.value = Matrix4.identity()..scale(2.0);
    await tester.pump();
    final before = transform.value.clone();
    service.input.events.clear();
    final pad = find.byKey(const ValueKey('rs-pod-pad'));
    final drag = await tester.startGesture(tester.getCenter(pad));
    // 按住不动先进入拖拽，再把手一路往右划。
    await tester.pump(const Duration(milliseconds: 400));
    for (var i = 0; i < 30; i++) {
      await drag.moveBy(const Offset(10, 0));
      await tester.pump(const Duration(milliseconds: 16));
    }
    await drag.up();
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
    expect(
      transform.value.getTranslation().x,
      lessThan(before.getTranslation().x),
      reason: '虚拟光标到了右边缘，画面跟着推过去',
    );
    expect(transform.value.getMaxScaleOnAxis(), closeTo(2.0, 0.01));
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  // ── 粘住的修饰键 / 键盘条 ──
  testWidgets(
    'sticky ⇧ is one-shot over the stream; the panel sends F1 and ⌘S',
    (tester) async {
      final service = await _openLive(tester);
      service.input.events.clear();
      await openKeys(tester);
      await tester.tap(find.text('⇧'));
      await tester.pump();
      expect(_keys(service.input), [(true, RfbKeysyms.shiftL)]);

      // 下一次指针按下+松开用掉一次性修饰键。
      await closeKeys(tester);
      await tester.tap(find.byType(InteractiveViewer));
      await tester.pump();
      expect(_keys(service.input).last, (false, RfbKeysyms.shiftL));

      await openKeys(tester);
      await tester.ensureVisible(find.text('F1'));
      await tester.pumpAndSettle();
      service.input.events.clear();
      await tester.tap(find.text('F1'));
      await tester.pump();
      expect(_keys(service.input), [(true, 0xFFBE), (false, 0xFFBE)]);

      service.input.events.clear();
      await tester.ensureVisible(find.text('⌘S'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('⌘S'));
      await tester.pump();
      expect(_keys(service.input), [
        (true, RfbKeysyms.cmdL),
        (true, 0x73),
        (false, 0x73),
        (false, RfbKeysyms.cmdL),
      ]);
      await closeKeys(tester);
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(seconds: 1));
    },
  );

  testWidgets('a host that uses ctrl rewrites the ⌘ chips', (tester) async {
    SharedPreferences.setMockInitialValues({'remote_screen_seen': true});
    final settings = await SettingsService.getInstance();
    final service = _Service(settings)..hostModifier = 'ctrl';
    await tester.pumpWidget(
      MaterialApp(
        home: RemoteScreenScreen(
          settings: settings,
          service: service,
          initialControl: true,
        ),
      ),
    );
    await tester.pump();
    await tester.runAsync(
      () => Future<void>.delayed(const Duration(milliseconds: 30)),
    );
    await tester.pump();
    await openKeys(tester);
    await tester.ensureVisible(find.text('CtrlA'));
    await tester.pumpAndSettle();
    expect(find.text('⌘A'), findsNothing);
    expect(find.text('CtrlA'), findsOneWidget);
    service.input.events.clear();
    await tester.tap(find.text('CtrlA'));
    await tester.pump();
    expect(_keys(service.input), [
      (true, RfbKeysyms.ctrlL),
      (true, 0x61),
      (false, 0x61),
      (false, RfbKeysyms.ctrlL),
    ]);
    await closeKeys(tester);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets(
    'compat mode rides a one-shot ⇧ on the HTTP pointer, then drops it',
    (tester) async {
      SharedPreferences.setMockInitialValues({'remote_screen_seen': true});
      final settings = await SettingsService.getInstance();
      final service = _Service(settings, fallback: true);
      await tester.pumpWidget(
        MaterialApp(
          home: RemoteScreenScreen(
            settings: settings,
            service: service,
            initialControl: true,
          ),
        ),
      );
      await tester.pump();
      final stage = find.byType(InteractiveViewer);
      expect(stage, findsOneWidget);
      await openKeys(tester);
      await tester.tap(find.text('⇧'));
      await tester.pump();
      await closeKeys(tester);
      service.requests.clear();
      await tester.tap(stage);
      await tester.pump(const Duration(milliseconds: 20));
      final firstPress = service.requests
          .where((r) => r['op'] == 'pointer' && r['mask'] == 1)
          .toList();
      expect(firstPress, isNotEmpty);
      expect(firstPress.first['mods'], ['shift']);

      service.requests.clear();
      await tester.tap(stage);
      await tester.pump(const Duration(milliseconds: 20));
      final secondPress = service.requests
          .where((r) => r['op'] == 'pointer' && r['mask'] == 1)
          .toList();
      expect(secondPress, isNotEmpty);
      expect(secondPress.every((r) => !r.containsKey('mods')), isTrue);
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(seconds: 1));
    },
  );

  testWidgets('a locked ⌘ survives pointer use and panel chords', (
    tester,
  ) async {
    final service = await _openLive(tester);
    await openKeys(tester);
    await tester.ensureVisible(find.text('⌘'));
    await tester.pumpAndSettle();
    service.input.events.clear();
    // 连点两下 = 锁定：第一下按下 ⌘，第二下只改状态。
    await tester.tap(find.text('⌘'));
    await tester.tap(find.text('⌘'));
    await tester.pump();
    expect(_keys(service.input), [(true, RfbKeysyms.cmdL)]);

    // 指针按下+松开不会用掉锁定态。
    await closeKeys(tester);
    service.input.events.clear();
    await tester.tap(find.byType(InteractiveViewer));
    await tester.pump();
    expect(_keys(service.input), isEmpty);

    // 和弦里 ⌘ 已经按着：不能再发一次 down，更不能替它发 up。
    await openKeys(tester);
    service.input.events.clear();
    await tester.ensureVisible(find.text('⌘C'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('⌘C'));
    await tester.pump();
    expect(_keys(service.input), [(true, 0x63), (false, 0x63)]);

    service.input.events.clear();
    await tester.ensureVisible(find.text('⌘'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('⌘'));
    await tester.pump();
    expect(_keys(service.input), [(false, RfbKeysyms.cmdL)]);
    await closeKeys(tester);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('holding ⌫ keeps sending BackSpace', (tester) async {
    final service = await _openLive(tester);
    await openKeys(tester);
    await tester.ensureVisible(find.text('⌫'));
    await tester.pumpAndSettle();
    service.input.events.clear();
    final hold = await tester.startGesture(tester.getCenter(find.text('⌫')));
    await tester.pump(const Duration(milliseconds: 30));
    expect(
      _keys(service.input).where((k) => k.$1).length,
      1,
      reason: '第一发在按下时立即发出',
    );
    await tester.pump(const Duration(milliseconds: 400));
    await tester.pump(const Duration(milliseconds: 75));
    await tester.pump(const Duration(milliseconds: 75));
    await tester.pump(const Duration(milliseconds: 75));
    await hold.up();
    await tester.pump();
    final presses = _keys(
      service.input,
    ).where((k) => k.$1 && k.$2 == RfbKeysyms.backspace).length;
    expect(presses, greaterThanOrEqualTo(4));
    await closeKeys(tester);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('a zoomed drag into the stage edge auto-pans the view', (
    tester,
  ) async {
    final service = await _openLive(tester);
    final stage = find.byType(InteractiveViewer);
    final transform = tester
        .widget<InteractiveViewer>(stage)
        .transformationController!;
    transform.value = Matrix4.identity()..scale(2.0);
    await tester.pump();
    final before = transform.value.clone();
    service.input.events.clear();
    await tester.tap(find.byKey(const ValueKey('rs-direct-drag')));
    await tester.pump();
    final drag = await tester.startGesture(tester.getCenter(stage));
    for (var i = 0; i < 30; i++) {
      await drag.moveBy(const Offset(14, 0));
      await tester.pump(const Duration(milliseconds: 16));
    }
    final stoppedFinger = transform.value.clone();
    await tester.pump(const Duration(milliseconds: 100));
    await tester.pump(const Duration(milliseconds: 100));
    expect(
      transform.value.getTranslation().x,
      lessThan(stoppedFinger.getTranslation().x),
    );
    await drag.up();
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
    expect(
      transform.value.getTranslation().x,
      lessThan(before.getTranslation().x),
      reason: '靠近右边缘时画面被推向左侧',
    );
    expect(transform.value.getMaxScaleOnAxis(), closeTo(2.0, 0.01));
    expect(
      service.input.events.where((e) => e[0] == 5 && e[1] == 1),
      isNotEmpty,
      reason: '拖拽本身照常发给远端',
    );
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('整屏鼠标的左键与另一指移动可组合，松开按钮不补点击', (tester) async {
    final service = await _openLive(tester);
    await tester.tap(find.byKey(const ValueKey('rs-input-mode')));
    await tester.pump();
    final button = await tester.startGesture(
      tester.getCenter(find.byKey(const ValueKey('rs-mouse-left'))),
      pointer: 20,
    );
    final finger = await tester.startGesture(
      const Offset(300, 250),
      pointer: 21,
    );
    await finger.moveBy(const Offset(30, 0));
    await tester.pump(const Duration(milliseconds: 16));
    expect(_pointers(service.input).every((p) => p.$1 == 1), isTrue);
    await button.up();
    expect(_pointers(service.input).last.$1, 0);
    final count = service.input.events.length;
    await finger.up();
    await tester.pump();
    expect(service.input.events.length, count);
    service.input.events.clear();
    final button2 = await tester.startGesture(
      tester.getCenter(find.byKey(const ValueKey('rs-mouse-left'))),
      pointer: 22,
    );
    final still = await tester.startGesture(
      const Offset(300, 250),
      pointer: 23,
    );
    await button2.up();
    await still.up();
    await tester.pump();
    expect(_pointers(service.input).map((p) => p.$1).toList(), [1, 0]);
    await tester.pumpWidget(const SizedBox());
    await tester.pump();
  });

  testWidgets('虚拟鼠标锁住时舞台不能抢按键，模式切换释放锁', (tester) async {
    final service = await _openLive(tester, pod: true);
    await tester.tap(find.byKey(const ValueKey('rs-mouse-lock')));
    await tester.pump();
    expect(_pointers(service.input).last.$1, 1);
    final count = service.input.events.length;
    await tester.tapAt(const Offset(200, 200));
    await tester.pump();
    expect(service.input.events.length, count);
    await tester.tap(find.byKey(const ValueKey('rs-input-mode')));
    await tester.pump();
    expect(_pointers(service.input).last.$1, 0);
    expect(find.text('释放'), findsNothing);
    await tester.pumpWidget(const SizedBox());
    await tester.pump();
  });

  testWidgets('系统 cancel 不执行点击，后台释放鼠标锁且回来不恢复', (tester) async {
    final service = await _openLive(tester, pod: true);
    final p = await tester.startGesture(
      tester.getCenter(find.byKey(const ValueKey('rs-pod-pad'))),
    );
    await p.cancel();
    await tester.pump();
    expect(service.input.events, isEmpty);
    await tester.tap(find.byKey(const ValueKey('rs-mouse-lock')));
    await tester.pump();
    expect(_pointers(service.input).last.$1, 1);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    expect(_pointers(service.input).last.$1, 0);
    final count = service.input.events.length;
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pump();
    await tester.pump(const Duration(seconds: 4));
    expect(service.input.events.length, count);
    await tester.pumpWidget(const SizedBox());
    await tester.pump();
  });

  testWidgets('手机黑边不点击远端，开始在黑边滑入画面也不拖选', (tester) async {
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final service = await _openLive(tester);
    final p = await tester.startGesture(const Offset(80, 180));
    await tester.pump(const Duration(milliseconds: 500));
    await p.moveTo(const Offset(80, 400));
    await p.up();
    await tester.pump();
    expect(service.input.events, isEmpty);
    await tester.pumpWidget(const SizedBox());
    await tester.pump();
  });

  testWidgets('滚轮整段触摸独占输入，结束后画面才能点击', (tester) async {
    final service = await _openLive(tester);
    await tester.tap(find.byKey(const ValueKey('rs-input-mode')));
    await tester.pump();
    final wheel = await tester.startGesture(
      tester.getCenter(find.byKey(const ValueKey('rs-mouse-wheel'))),
      pointer: 30,
    );
    await tester.tapAt(const Offset(300, 250));
    await tester.pump();
    expect(service.input.events, isEmpty);
    await wheel.moveBy(const Offset(0, 30));
    await tester.pump();
    expect(_pointers(service.input).map((p) => p.$1).toList(), [8, 0]);
    await wheel.up();
    await tester.tapAt(const Offset(300, 250));
    await tester.pump();
    expect(_pointers(service.input).map((p) => p.$1).toList(), [8, 0, 1, 0]);
    await tester.pumpWidget(const SizedBox());
    await tester.pump();
  });

  testWidgets('慢 JPEG 滚动在抬手后丢弃积压，不继续滚动', (tester) async {
    SharedPreferences.setMockInitialValues({'remote_screen_seen': true});
    final settings = await SettingsService.getInstance();
    final service = _Service(settings, fallback: true)
      ..scrollGate = Completer<void>();
    await tester.pumpWidget(
      MaterialApp(
        home: RemoteScreenScreen(
          settings: settings,
          service: service,
          initialControl: true,
        ),
      ),
    );
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey('rs-input-mode')));
    await tester.pump();
    final wheel = await tester.startGesture(
      tester.getCenter(find.byKey(const ValueKey('rs-mouse-wheel'))),
    );
    await wheel.moveBy(const Offset(0, 100));
    await tester.pump();
    expect(service.requests.where((r) => r['op'] == 'scroll').length, 1);
    await wheel.up();
    service.scrollGate!.complete();
    await tester.pump();
    await tester.pump();
    expect(service.requests.where((r) => r['op'] == 'scroll').length, 1);
    await tester.pumpWidget(const SizedBox());
    await tester.pump();
  });

  testWidgets('复制快捷键在 JPEG 最后一个抬键完成之后发送', (tester) async {
    SharedPreferences.setMockInitialValues({'remote_screen_seen': true});
    final settings = await SettingsService.getInstance();
    final service = _Service(settings, fallback: true)
      ..pointerGate = Completer<void>();
    await tester.pumpWidget(
      MaterialApp(
        home: RemoteScreenScreen(
          settings: settings,
          service: service,
          initialControl: true,
        ),
      ),
    );
    await tester.pump();
    final p = await tester.startGesture(const Offset(300, 250));
    await tester.pump(const Duration(milliseconds: 400));
    await p.moveBy(const Offset(40, 0));
    await p.up();
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey('rs-copy-selection')));
    await tester.pump();
    expect(service.requests.where((r) => r['op'] == 'press'), isEmpty);
    service.pointerGate!.complete();
    await tester.pump();
    await tester.pump();
    final relevant = service.requests
        .where((r) => r['op'] == 'pointer' || r['op'] == 'press')
        .toList();
    expect(relevant.last['op'], 'press');
    expect(relevant.last['keys'], 'cmd+c');
    expect(relevant[relevant.length - 2]['mask'], 0);
    await tester.pumpWidget(const SizedBox());
    await tester.pump();
  });

  testWidgets('输入法直接提交中文，候选期间不发送；点击远端仍保持输入连接', (tester) async {
    final service = await _openLive(tester);
    await tester.tap(find.byKey(const ValueKey('rs-rail-keys')));
    await tester.pump();
    await tester.pump();
    expect(find.text('输入法'), findsOneWidget);
    expect(find.text('电脑键盘'), findsOneWidget);
    expect(find.byKey(const ValueKey('rs-key-send')), findsNothing);
    expect(tester.testTextInput.isVisible, isTrue);
    const seed = RemoteImeController.sentinel;
    tester.testTextInput.updateEditingValue(
      const TextEditingValue(
        text: '${seed}nihao',
        selection: TextSelection.collapsed(offset: 6),
        composing: TextRange(start: 1, end: 6),
      ),
    );
    await tester.pump();
    expect(service.input.events, isEmpty);
    tester.testTextInput.updateEditingValue(
      const TextEditingValue(
        text: '$seed你好',
        selection: TextSelection.collapsed(offset: 3),
      ),
    );
    await tester.pump();
    expect(_keys(service.input), [
      (true, 0x01004f60),
      (false, 0x01004f60),
      (true, 0x0100597d),
      (false, 0x0100597d),
    ]);
    await tester.tapAt(const Offset(300, 150));
    await tester.pump();
    expect(tester.testTextInput.isVisible, isTrue);
    service.input.events.clear();
    tester.testTextInput.updateEditingValue(
      const TextEditingValue(
        text: '$seed\n',
        selection: TextSelection.collapsed(offset: 2),
      ),
    );
    await tester.pump();
    expect(_keys(service.input), [
      (true, RfbKeysyms.enter),
      (false, RfbKeysyms.enter),
    ]);
    await tester.pumpWidget(const SizedBox());
    await tester.pump();
  });

  testWidgets('输入法与电脑键盘互斥，切换取消未确认候选并保留倍率', (tester) async {
    final service = await _openLive(tester);
    final xform = tester
        .widget<InteractiveViewer>(find.byType(InteractiveViewer))
        .transformationController!;
    xform.value = Matrix4.identity()..scale(2.0);
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey('rs-rail-keys')));
    await tester.pump();
    await tester.pump();
    tester.testTextInput.updateEditingValue(
      const TextEditingValue(
        text: '​ni',
        selection: TextSelection.collapsed(offset: 3),
        composing: TextRange(start: 1, end: 3),
      ),
    );
    await tester.tap(find.byKey(const ValueKey('rs-computer-tab')));
    await tester.pump();
    expect(service.input.events, isEmpty);
    expect(tester.testTextInput.isVisible, isFalse);
    expect(find.byKey(const ValueKey('rs-ime-input')), findsNothing);
    expect(find.text('F1'), findsOneWidget);
    expect(xform.value.getMaxScaleOnAxis(), 2.0);
    await tester.tap(find.text('⌃'));
    await tester.pump();
    expect(_keys(service.input).last, (true, RfbKeysyms.ctrlL));
    await tester.tap(find.byKey(const ValueKey('rs-ime-tab')));
    await tester.pump();
    await tester.pump();
    expect(tester.testTextInput.isVisible, isTrue);
    expect(_keys(service.input).last, (false, RfbKeysyms.ctrlL));
    expect(find.text('F1'), findsNothing);
    final input = tester.widget<TextField>(
      find.byKey(const ValueKey('rs-ime-input')),
    );
    expect(input.controller!.text, RemoteImeController.sentinel);
    await tester.pumpWidget(const SizedBox());
    await tester.pump();
  });

  testWidgets('电脑退格轻点一次只发一次，长按松开不补发', (tester) async {
    final service = await _openLive(tester);
    await openKeys(tester);
    final key = find.byKey(const ValueKey('rs-repeat-backspace'));
    await tester.tap(key);
    await tester.pump();
    expect(_keys(service.input), [
      (true, RfbKeysyms.backspace),
      (false, RfbKeysyms.backspace),
    ]);
    service.input.events.clear();
    final finger = await tester.startGesture(tester.getCenter(key));
    await tester.pump(const Duration(milliseconds: 550));
    final count = _keys(service.input).length;
    expect(count, greaterThan(2));
    await finger.up();
    await tester.pump(const Duration(seconds: 1));
    expect(_keys(service.input).length, count);
    await tester.pumpWidget(const SizedBox());
    await tester.pump();
  });

  testWidgets('慢 JPEG 下直接输入、退格、回车与后续点击保持顺序', (tester) async {
    SharedPreferences.setMockInitialValues({'remote_screen_seen': true});
    final settings = await SettingsService.getInstance();
    final service = _Service(settings, fallback: true)
      ..typeGate = Completer<void>();
    await tester.pumpWidget(
      MaterialApp(
        home: RemoteScreenScreen(
          settings: settings,
          service: service,
          initialControl: true,
        ),
      ),
    );
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey('rs-rail-keys')));
    await tester.pump();
    await tester.pump();
    tester.testTextInput.enterText('你');
    tester.testTextInput.enterText('好');
    tester.testTextInput.updateEditingValue(TextEditingValue.empty);
    tester.testTextInput.enterText('\n');
    await tester.tapAt(const Offset(300, 150));
    await tester.pump();
    expect(service.requests.where((r) => r['op'] == 'type').length, 1);
    service.typeGate!.complete();
    await tester.pump();
    await tester.pump();
    final ops = service.requests
        .where((r) => ['type', 'press', 'pointer'].contains(r['op']))
        .toList();
    expect(ops.map((r) => r['op']), [
      'type',
      'type',
      'press',
      'type',
      'pointer',
      'pointer',
    ]);
    expect(ops[0]['text'], '你');
    expect(ops[1]['text'], '好');
    expect(ops[2]['keys'], 'backspace');
    expect(ops[3]['text'], '\n');
    await tester.pumpWidget(const SizedBox());
    await tester.pump();
  });

  testWidgets('慢链路松开连发键后，只保留首次按键，不回放积压连发', (tester) async {
    SharedPreferences.setMockInitialValues({'remote_screen_seen': true});
    final settings = await SettingsService.getInstance();
    final service = _Service(settings, fallback: true)
      ..typeGate = Completer<void>();
    await tester.pumpWidget(
      MaterialApp(
        home: RemoteScreenScreen(
          settings: settings,
          service: service,
          initialControl: true,
        ),
      ),
    );
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey('rs-rail-keys')));
    await tester.pump();
    await tester.pump();
    tester.testTextInput.enterText('文字');
    await tester.tap(find.byKey(const ValueKey('rs-computer-tab')));
    await tester.pump();
    final finger = await tester.startGesture(
      tester.getCenter(find.byKey(const ValueKey('rs-repeat-backspace'))),
    );
    await tester.pump(const Duration(milliseconds: 550));
    await finger.up();
    service.typeGate!.complete();
    await tester.pump();
    await tester.pump();
    final presses = service.requests.where((r) => r['op'] == 'press').toList();
    expect(presses.length, 1);
    expect(presses.single['keys'], 'backspace');
    await tester.pumpWidget(const SizedBox());
    await tester.pump();
  });

  testWidgets('直接输入失败后不继续发送积压文字，关闭键盘并显示错误', (tester) async {
    SharedPreferences.setMockInitialValues({'remote_screen_seen': true});
    final settings = await SettingsService.getInstance();
    final service = _Service(settings, fallback: true)
      ..typeGate = Completer<void>()
      ..failType = true;
    await tester.pumpWidget(
      MaterialApp(
        home: RemoteScreenScreen(
          settings: settings,
          service: service,
          initialControl: true,
        ),
      ),
    );
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey('rs-rail-keys')));
    await tester.pump();
    await tester.pump();
    tester.testTextInput.enterText('第一段');
    tester.testTextInput.enterText('后续段');
    service.typeGate!.complete();
    await tester.pump();
    await tester.pump();
    expect(service.requests.where((r) => r['op'] == 'type').length, 1);
    expect(find.byKey(const ValueKey('rs-ime-input')), findsNothing);
    await tester.pumpWidget(const SizedBox());
    await tester.pump();
  });

  testWidgets('横屏与系统键盘收起动画期间面板不溢出', (tester) async {
    tester.view.physicalSize = const Size(844, 390);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    await _openLive(tester);
    tester.view.viewInsets = const FakeViewPadding(bottom: 230);
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey('rs-rail-keys')));
    await tester.pump();
    await tester.pump();
    expect(tester.takeException(), isNull);
    await tester.tap(find.byKey(const ValueKey('rs-computer-tab')));
    await tester.pump();
    expect(tester.takeException(), isNull);
    tester.view.viewInsets = const FakeViewPadding();
    await tester.pump();
    expect(tester.takeException(), isNull);
    expect(find.text('F1'), findsOneWidget);
    await tester.pumpWidget(const SizedBox());
    await tester.pump();
  });

  // The geometry matrix: every combination a real phone can be in. A tap must
  // reach the remote as press + release at the source pixel under the finger,
  // and nothing may throw or push the picture out of the viewport. The -0.0
  // clamp bug only existed when the picture exactly fills one axis — true on
  // a portrait phone, never in the default 800×600 test window.
  const viewports = <String, (Size, double)>{
    'iPhone portrait': (Size(393, 852), 3),
    'iPhone landscape': (Size(852, 393), 3),
    'Android portrait': (Size(360, 780), 3),
    'iPad portrait': (Size(1024, 1366), 2),
  };
  const sources = <String, (int, int)>{
    'H.264 decoded 1280×832': (1280, 832),
    'RFB logical 1470×956': (1470, 956),
  };
  for (final vp in viewports.entries) {
    for (final src in sources.entries) {
      for (final zoom in [1.0, 2.0]) {
        final name = '${vp.key} · ${src.key} · ${zoom}x';
        testWidgets('geometry matrix: $name', (tester) async {
          tester.view.physicalSize = vp.value.$1 * vp.value.$2;
          tester.view.devicePixelRatio = vp.value.$2;
          addTearDown(tester.view.reset);
          await _geometryCase(
            tester,
            srcW: src.value.$1,
            srcH: src.value.$2,
            zoom: zoom,
          );
        });
      }
    }
  }
}

List<(int, int, int)> _pointers(_Source s) => [
  for (final e in s.events)
    if (e[0] == 5) (e[1], (e[2] << 8) | e[3], (e[4] << 8) | e[5]),
];

/// KeyEvent：[type=4][down][pad u16][keysym be32]。
List<(bool, int)> _keys(_Source s) => [
  for (final e in s.events)
    if (e.length >= 8 && e[0] == 4)
      (e[1] != 0, (e[4] << 24) | (e[5] << 16) | (e[6] << 8) | e[7]),
];

Future<void> _geometryCase(
  WidgetTester tester, {
  required int srcW,
  required int srcH,
  required double zoom,
}) async {
  final service = await _openLive(tester, width: srcW, height: srcH);
  final stage = find.byType(InteractiveViewer);
  expect(stage, findsOneWidget, reason: 'the live picture must be on screen');
  final transform = tester
      .widget<InteractiveViewer>(stage)
      .transformationController!;
  final vp = tester.getSize(stage);
  final origin = tester.getTopLeft(stage);
  // Same fit as _stage(): contain, centred by _zoomStage.
  final scale = vp.width / srcW < vp.height / srcH
      ? vp.width / srcW
      : vp.height / srcH;
  final dw = srcW * scale, dh = srcH * scale;
  final offX = (vp.width - dw) / 2, offY = (vp.height - dh) / 2;

  void expectInBounds(String when) {
    final m = transform.value;
    final s = m.getMaxScaleOnAxis();
    final left = m.entry(0, 3) + s * offX, top = m.entry(1, 3) + s * offY;
    final w = s * dw, h = s * dh;
    for (final (pos, len, vlen, axis) in [
      (left, w, vp.width, 'x'),
      (top, h, vp.height, 'y'),
    ]) {
      if (len <= vlen + 0.5) {
        expect(
          pos,
          closeTo((vlen - len) / 2, 0.5),
          reason: '$when: $axis centred',
        );
      } else {
        expect(
          pos,
          lessThanOrEqualTo(0.5),
          reason: '$when: $axis covers start',
        );
        expect(
          pos + len,
          greaterThanOrEqualTo(vlen - 0.5),
          reason: '$when: $axis covers end',
        );
      }
    }
  }

  if (zoom != 1.0) {
    transform.value = Matrix4.identity()
      ..translate(vp.width / 2 * (1 - zoom), vp.height / 2 * (1 - zoom))
      ..scale(zoom);
    await tester.pump();
    expect(transform.value.getMaxScaleOnAxis(), closeTo(zoom, 1e-9));
  }
  expectInBounds('before input');

  // An off-centre point inside the visible part of the picture: the centre
  // maps to the centre under any uniform scale and would hide mapping bugs.
  final m = transform.value;
  final picture = MatrixUtils.transformRect(
    m,
    Rect.fromLTWH(offX, offY, dw, dh),
  ).intersect(Offset.zero & vp);
  final point =
      picture.topLeft + Offset(picture.width * 0.7, picture.height * 0.35);
  final content = MatrixUtils.transformPoint(Matrix4.inverted(m), point);
  final expectX = (content.dx - offX) / dw * srcW;
  final expectY = (content.dy - offY) / dh * srcH;

  service.input.events.clear();
  final tap = await tester.startGesture(origin + point);
  await tester.pump(const Duration(milliseconds: 60));
  await tap.up();
  await tester.pump(const Duration(milliseconds: 600));
  expect(tester.takeException(), isNull);
  final tapped = _pointers(service.input);
  final press = tapped.indexWhere((p) => p.$1 == 1);
  expect(
    press,
    isNot(-1),
    reason: 'a tap must press the remote button: $tapped',
  );
  final release = tapped.indexWhere((p) => p.$1 == 0, press);
  expect(release, isNot(-1), reason: 'the press must be released: $tapped');
  final (_, px, py) = tapped[press];
  expect((tapped[release].$2, tapped[release].$3), (px, py));
  expect(px, inInclusiveRange(0, srcW - 1));
  expect(py, inInclusiveRange(0, srcH - 1));
  // 舞台永远是直接触摸：落点就是手指位置。
  expect(px, closeTo(expectX, 1.01));
  expect(py, closeTo(expectY, 1.01));
  expect(transform.value, m, reason: 'a tap must not move the view');

  service.input.events.clear();
  final swipe = await tester.startGesture(origin + point - const Offset(40, 0));
  for (var i = 0; i < 6; i++) {
    await swipe.moveBy(const Offset(12, 3));
    await tester.pump(const Duration(milliseconds: 16));
  }
  await swipe.up();
  await tester.pumpAndSettle();
  expect(tester.takeException(), isNull);
  final moved = _pointers(service.input);
  expect(moved, isEmpty, reason: '直接滑动只移动视野');
  expectInBounds('after swipe');

  await tester.pumpWidget(const SizedBox());
  await tester.pump(const Duration(seconds: 1));
}
