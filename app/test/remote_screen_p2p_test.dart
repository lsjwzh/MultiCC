// 「🖥 屏幕」P2P 复用器：信令顺序、帧来源切换、分片拼帧、回退与重试。
import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:multicc_app/services/remote_screen_p2p.dart';

Uint8List _frame(int type, List<int> payload) {
  final out = Uint8List(5 + payload.length);
  out[0] = type;
  final len = payload.length;
  out[1] = (len >> 24) & 0xff;
  out[2] = (len >> 16) & 0xff;
  out[3] = (len >> 8) & 0xff;
  out[4] = len & 0xff;
  out.setRange(5, out.length, payload);
  return out;
}

List<int> _frameBytes(Uint8List frame) => frame.toList();

Future<void> _pumpUntil(
  bool Function() condition, [
  Duration limit = const Duration(seconds: 2),
]) async {
  final deadline = DateTime.now().add(limit);
  while (!condition()) {
    if (DateTime.now().isAfter(deadline)) fail('condition not met in time');
    await Future<void>.delayed(const Duration(milliseconds: 2));
  }
}

/// 假对端：手动控制“打开/关闭”，并记录收到的信令与输入。
class _FakePeer implements RtcPeer {
  final _opened = StreamController<void>.broadcast();
  final _closed = StreamController<void>.broadcast();
  final _incoming = StreamController<Uint8List>.broadcast();
  final _candidates = StreamController<Map<String, dynamic>>.broadcast();

  bool _open = false;
  bool closedByMux = false;
  String offer = 'offer-sdp';
  final List<String> answers = <String>[];
  final List<Map<String, dynamic>> added = <Map<String, dynamic>>[];
  final List<Uint8List> sent = <Uint8List>[];

  @override
  Stream<void> get opened => _opened.stream;
  @override
  Stream<void> get closed => _closed.stream;
  @override
  Stream<Uint8List> get incoming => _incoming.stream;
  @override
  Stream<Map<String, dynamic>> get candidates => _candidates.stream;
  @override
  bool get isOpen => _open;

  @override
  Future<String> createOffer() async => offer;

  @override
  Future<void> acceptAnswer(String sdp) async => answers.add(sdp);

  @override
  Future<void> addCandidate({
    required String candidate,
    String? sdpMid,
    int? sdpMLineIndex,
  }) async {
    added.add({
      'candidate': candidate,
      'sdpMid': sdpMid,
      'sdpMLineIndex': sdpMLineIndex,
    });
  }

  @override
  void send(Uint8List bytes) => sent.add(bytes);

  @override
  Future<void> close() async {
    closedByMux = true;
    _open = false;
    await _opened.close();
    await _closed.close();
    await _incoming.close();
    await _candidates.close();
  }

  // —— 测试驱动 ——
  void openChannel() {
    _open = true;
    _opened.add(null);
  }

  void emit(Uint8List bytes) => _incoming.add(bytes);

  void emitLocalCandidate(Map<String, dynamic> candidate) =>
      _candidates.add(candidate);

  Future<void> drop() async {
    _open = false;
    _closed.add(null);
  }
}

class _Rig {
  _Rig({
    Duration openTimeout = const Duration(seconds: 10),
    Duration retryDelay = const Duration(seconds: 30),
    int maxRetries = 1,
  }) {
    mux = RemoteScreenP2pMux(
      peerFactory: (iceServers) async {
        iceSeen.add(iceServers);
        final peer = _FakePeer();
        peers.add(peer);
        return peer;
      },
      sendWs: wsInput.add,
      sendSignal: signals.add,
      onDirectChanged: directChanges.add,
      openTimeout: openTimeout,
      retryDelay: retryDelay,
      maxRetries: maxRetries,
    );
    mux.frames.listen(frames.add);
  }

  final List<List<Map<String, dynamic>>> iceSeen = [];
  final List<_FakePeer> peers = [];
  final List<Uint8List> wsInput = [];
  final List<Map<String, dynamic>> signals = [];
  final List<bool> directChanges = [];
  final List<Uint8List> frames = [];
  late final RemoteScreenP2pMux mux;

  _FakePeer get peer => peers.last;

  Iterable<Map<String, dynamic>> signalsOf(String type) =>
      signals.where((signal) => signal['t'] == type);

  void hello({List<Map<String, dynamic>> iceServers = const []}) {
    mux.onWsText(
      jsonEncode({'t': 'rtc-hello', 'iceServers': iceServers}),
    );
  }

  void active(bool on) => mux.onWsText(jsonEncode({'t': 'rtc-active', 'on': on}));

  Future<void> dispose() => mux.dispose();
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('信令顺序：hello → offer；answer / 远端 ICE 交给对端，本地 ICE 上报', () async {
    final rig = _Rig();
    addTearDown(rig.dispose);

    rig.hello(iceServers: [
      {
        'urls': ['stun:stun.l.google.com:19302'],
      },
    ]);
    await _pumpUntil(() => rig.signalsOf('rtc-offer').isNotEmpty);

    expect(rig.peers, hasLength(1), reason: 'hello 只发起一次');
    expect(rig.iceSeen.single, isNotEmpty);
    expect(rig.signalsOf('rtc-offer').single['sdp'], 'offer-sdp');
    expect(rig.signals.first['t'], 'rtc-offer');

    rig.mux.onWsText(jsonEncode({'t': 'rtc-answer', 'sdp': 'the-answer'}));
    await _pumpUntil(() => rig.peer.answers.isNotEmpty);
    expect(rig.peer.answers.single, 'the-answer');

    rig.mux.onWsText(
      jsonEncode({
        't': 'rtc-ice',
        'candidate': {'candidate': 'remote-1', 'sdpMid': '0', 'sdpMLineIndex': 1},
      }),
    );
    await _pumpUntil(() => rig.peer.added.isNotEmpty);
    expect(rig.peer.added.single, {
      'candidate': 'remote-1',
      'sdpMid': '0',
      'sdpMLineIndex': 1,
    });

    rig.peer.emitLocalCandidate({
      'candidate': 'local-1',
      'sdpMid': '0',
      'sdpMLineIndex': 0,
    });
    await _pumpUntil(() => rig.signalsOf('rtc-ice').isNotEmpty);
    expect(rig.signalsOf('rtc-ice').single['candidate'], {
      'candidate': 'local-1',
      'sdpMid': '0',
      'sdpMLineIndex': 0,
    });
    expect(rig.directChanges, isEmpty, reason: '还没 rtc-active');
  });

  test('rtc-active 之前只吐 WS 帧；DataChannel 帧先攒着，切换后补发并丢弃 WS 残余', () async {
    final rig = _Rig();
    addTearDown(rig.dispose);
    rig.hello();
    await _pumpUntil(() => rig.peers.isNotEmpty);

    final wsBefore = _frame(3, [1, 2, 3]);
    rig.mux.onWsBinary(wsBefore);
    await _pumpUntil(() => rig.frames.length == 1);

    final early = _frame(2, const [9, 9]);
    rig.peer.emit(early);
    await _pumpUntil(() => true); // 让 microtask 跑完
    expect(rig.frames, hasLength(1), reason: '直连未激活，DC 帧先攒着');
    expect(rig.directChanges, isEmpty);

    rig.active(true);
    await _pumpUntil(() => rig.frames.length >= 2);
    expect(_frameBytes(rig.frames.last), _frameBytes(early));
    expect(rig.directChanges, [true]);

    rig.mux.onWsBinary(_frame(3, const [7, 7, 7]));
    await Future<void>.delayed(const Duration(milliseconds: 20));
    expect(rig.frames, hasLength(2), reason: '直连期间丢弃 WS 残余帧');

    final live = _frame(3, const [4, 5, 6]);
    rig.peer.emit(live);
    await _pumpUntil(() => rig.frames.length >= 3);
    expect(_frameBytes(rig.frames.last), _frameBytes(live));
  });

  test('DataChannel 分片拼帧：帧头跨片、一帧多片、一片多帧', () async {
    final rig = _Rig();
    addTearDown(rig.dispose);
    rig.hello();
    await _pumpUntil(() => rig.peers.isNotEmpty);
    rig.active(true);

    final a = _frame(2, List<int>.generate(40, (i) => i));
    // 帧头都被切开：先给 2 字节，再给 1 字节，再给剩下。
    rig.peer.emit(Uint8List.fromList(a.sublist(0, 2)));
    rig.peer.emit(Uint8List.fromList(a.sublist(2, 3)));
    await Future<void>.delayed(const Duration(milliseconds: 20));
    expect(rig.frames, isEmpty);
    rig.peer.emit(Uint8List.fromList(a.sublist(3, 20)));
    await Future<void>.delayed(const Duration(milliseconds: 20));
    expect(rig.frames, isEmpty, reason: '还差尾巴');
    rig.peer.emit(Uint8List.fromList(a.sublist(20)));
    await _pumpUntil(() => rig.frames.length == 1);
    expect(_frameBytes(rig.frames.single), _frameBytes(a));

    // 一片里有两帧，随后再来一帧（跨片）。
    final b = _frame(3, const [1, 1, 1, 1]);
    final c = _frame(3, const [2, 2, 2]);
    final batched = Uint8List(b.length + 4)..setRange(0, b.length, b);
    batched.setRange(b.length, batched.length, c.sublist(0, 4));
    rig.peer.emit(batched);
    await _pumpUntil(() => rig.frames.length == 2);
    expect(_frameBytes(rig.frames[1]), _frameBytes(b));

    rig.peer.emit(Uint8List.fromList(c.sublist(4)));
    await _pumpUntil(() => rig.frames.length == 3);
    expect(_frameBytes(rig.frames[2]), _frameBytes(c));
  });

  test('rtc-active{off}：丢弃残余半帧、回 WS，并通知上层退回中继', () async {
    final rig = _Rig(retryDelay: const Duration(seconds: 30));
    addTearDown(rig.dispose);
    rig.hello();
    await _pumpUntil(() => rig.peers.isNotEmpty);
    rig.peer.openChannel();
    await _pumpUntil(() => rig.peer.isOpen);
    rig.active(true);
    await _pumpUntil(() => rig.directChanges.isNotEmpty);

    // 半帧（帧头说 100 字节，只给了 10 字节）。
    final partial = _frame(3, List<int>.filled(100, 5));
    rig.peer.emit(Uint8List.fromList(partial.sublist(0, 10)));
    await Future<void>.delayed(const Duration(milliseconds: 20));
    expect(rig.frames, isEmpty);

    rig.active(false);
    expect(rig.directChanges, [true, false]);
    expect(
      rig.signalsOf('rtc-close'),
      isNotEmpty,
      reason: '退回中继要关掉对端',
    );

    final ws = _frame(2, const [8, 8]);
    rig.mux.onWsBinary(ws);
    await _pumpUntil(() => rig.frames.length == 1);
    expect(_frameBytes(rig.frames.single), _frameBytes(ws));
    expect(rig.frames, hasLength(1), reason: '半帧不能漏出去');
  });

  test('DataChannel 关闭也退回 WS（服务端会补关键帧）', () async {
    final rig = _Rig();
    addTearDown(rig.dispose);
    rig.hello();
    await _pumpUntil(() => rig.peers.isNotEmpty);
    rig.peer.openChannel();
    rig.active(true);
    await _pumpUntil(() => rig.directChanges.isNotEmpty);

    await rig.peer.drop();
    await _pumpUntil(() => rig.directChanges.length == 2);
    expect(rig.directChanges, [true, false]);

    final ws = _frame(2, const [3, 3]);
    rig.mux.onWsBinary(ws);
    await _pumpUntil(() => rig.frames.isNotEmpty);
    expect(_frameBytes(rig.frames.single), _frameBytes(ws));
  });

  test('输入走向：直连期间走 DataChannel，否则走 WS', () async {
    final rig = _Rig();
    addTearDown(rig.dispose);
    rig.hello();
    await _pumpUntil(() => rig.peers.isNotEmpty);

    final before = Uint8List.fromList([0x4b]);
    rig.mux.send(before);
    expect(rig.wsInput, hasLength(1));
    expect(rig.peer.sent, isEmpty);

    rig.peer.openChannel();
    rig.active(true);
    await _pumpUntil(() => rig.directChanges.isNotEmpty);

    final direct = Uint8List.fromList([5, 1, 2, 3, 4]);
    rig.mux.send(direct);
    await _pumpUntil(() => rig.peer.sent.isNotEmpty);
    expect(_frameBytes(rig.peer.sent.single), _frameBytes(direct));
    expect(rig.wsInput, hasLength(1), reason: '直连期间不再走 WS');

    rig.active(false);
    final after = Uint8List.fromList([0x4b]);
    rig.mux.send(after);
    await _pumpUntil(() => rig.wsInput.length == 2);
    expect(_frameBytes(rig.wsInput.last), _frameBytes(after));
  });

  test('打开超时静默回落，只自动重试一次', () async {
    final rig = _Rig(
      openTimeout: const Duration(milliseconds: 40),
      retryDelay: const Duration(milliseconds: 30),
      maxRetries: 1,
    );
    addTearDown(rig.dispose);

    rig.hello();
    await _pumpUntil(() => rig.peers.isNotEmpty);
    expect(rig.peer.isOpen, isFalse);

    await _pumpUntil(() => rig.signalsOf('rtc-close').isNotEmpty);
    expect(rig.directChanges, isEmpty, reason: '从没直连过');
    expect(rig.peers.single.closedByMux, isTrue);

    // 重试一次：第二个对端。对端对象先建出来，offer 信令稍后才发，
    // 所以等信令而不是等对象（全量跑时机器忙会抢跑）。
    await _pumpUntil(() => rig.signalsOf('rtc-offer').length == 2);
    expect(rig.peers, hasLength(2));

    // 第二次仍然打不开：不会再重试。
    await _pumpUntil(() => !rig.peers.last.isOpen, const Duration(seconds: 1));
    await Future<void>.delayed(const Duration(milliseconds: 200));
    expect(rig.peers, hasLength(2), reason: '每条活流只自动重试一次');
    expect(rig.directChanges, isEmpty);
  });

  test('没有 hello 不发 offer；重复 hello 不会另起一个对端', () async {
    final rig = _Rig();
    addTearDown(rig.dispose);

    rig.mux.onWsText(jsonEncode({'t': 'rtc-answer', 'sdp': 'stray'}));
    rig.mux.onWsText(jsonEncode({'t': 'rtc-active', 'on': true}));
    await Future<void>.delayed(const Duration(milliseconds: 20));
    expect(rig.peers, isEmpty);
    expect(rig.signals, isEmpty);

    rig.hello();
    await _pumpUntil(() => rig.peers.length == 1);
    rig.hello();
    await Future<void>.delayed(const Duration(milliseconds: 20));
    expect(rig.peers, hasLength(1));
  });

  test('dispose 关闭对端与帧流', () async {
    final rig = _Rig();
    rig.hello();
    await _pumpUntil(() => rig.peers.isNotEmpty);
    final peer = rig.peer;

    await rig.mux.dispose();
    expect(peer.closedByMux, isTrue);
    expect(rig.mux.direct, isFalse);

    // dispose 之后来的东西一律忽略。
    rig.mux.onWsBinary(_frame(3, const [1]));
    expect(rig.frames, isEmpty);
  });

  test('超长帧头（>8MB）视为通道坏了，回退中继', () async {
    final rig = _Rig();
    addTearDown(rig.dispose);
    rig.hello();
    await _pumpUntil(() => rig.peers.isNotEmpty);
    rig.peer.openChannel();
    rig.active(true);
    await _pumpUntil(() => rig.directChanges.isNotEmpty);

    rig.peer.emit(Uint8List.fromList([3, 0xff, 0xff, 0xff, 0xff]));
    await _pumpUntil(() => rig.directChanges.length == 2);
    expect(rig.directChanges, [true, false]);
    expect(rig.frames, isEmpty);
  });

  test('fallbackToRelay 在直连态退回中继并发送 rtc-close', () async {
    final rig = _Rig();
    addTearDown(rig.dispose);
    rig.hello();
    await _pumpUntil(() => rig.peers.isNotEmpty);
    rig.peer.openChannel();
    rig.active(true);
    await _pumpUntil(() => rig.directChanges.isNotEmpty);
    expect(rig.mux.direct, isTrue);

    rig.mux.fallbackToRelay();
    await _pumpUntil(() => rig.directChanges.length == 2);
    expect(rig.directChanges, [true, false]);
    expect(rig.mux.direct, isFalse);
    expect(rig.signalsOf('rtc-close'), isNotEmpty);
  });

  test('多通道 P2P：按钮边沿走 input(0x45+epoch)、纯移动走 motion(epoch+seq)、控制消息走 input', () async {
    final peers = <_FakeMultiChannelPeer>[];
    final wsInput = <Uint8List>[];
    final signals = <Map<String, dynamic>>[];
    final directChanges = <bool>[];
    final frames = <Uint8List>[];

    final mux = RemoteScreenP2pMux(
      peerFactory: (_) async {
        final p = _FakeMultiChannelPeer();
        peers.add(p);
        return p;
      },
      sendWs: wsInput.add,
      sendSignal: signals.add,
      onDirectChanged: directChanges.add,
    );
    addTearDown(mux.dispose);
    mux.frames.listen(frames.add);

    expect(mux.maxRetries, 3);

    // 未直连时 sendPointer 走 WS 6 字节 RFB，sendControl 也走 WS。
    mux.sendPointer(1, 10, 20);
    mux.sendControl(Uint8List.fromList([0x4b]));
    expect(wsInput, [
      [5, 1, 0, 10, 0, 20],
      [0x4b],
    ]);

    mux.onWsText(jsonEncode({'t': 'rtc-hello', 'iceServers': []}));
    await _pumpUntil(() => peers.isNotEmpty);
    final peer = peers.single;
    peer.openAll();

    // controlIncoming 在 rtc-active 之前也能直接拼帧透传（如 T_PONG / T_CONFIG）。
    final earlyPong = _frame(4, const [0, 0, 0, 1, 0, 0, 5, 0xdc]);
    peer.emitControl(Uint8List.fromList(earlyPong.sublist(0, 3)));
    peer.emitControl(Uint8List.fromList(earlyPong.sublist(3)));
    await _pumpUntil(() => frames.length == 1);
    expect(_frameBytes(frames.single), _frameBytes(earlyPong));

    mux.onWsText(jsonEncode({'t': 'rtc-active', 'on': true}));
    await _pumpUntil(() => directChanges.length == 1);

    // sendControl 优先走 input 通道。
    mux.sendControl(Uint8List.fromList([0x50, 0, 0, 0, 1]));
    expect(peer.inputSent.single, [0x50, 0, 0, 0, 1]);
    expect(peer.sent, isEmpty);

    peer.inputSent.clear();

    // 首次指针事件建立 epoch=1（mask=0 != -1）→ 9 字节 0x45 走 input。
    mux.sendPointer(0, 100, 200);
    expect(peer.inputSent.last, [0x45, 0, 1, 5, 0, 0, 100, 0, 200]);
    expect(peer.motionSent, isEmpty);

    // 同 mask 纯移动 → 10 字节 [epoch=1][seq=1,2][RFB] 走 motion。
    mux.sendPointer(0, 105, 205);
    mux.sendPointer(0, 110, 210);
    expect(peer.motionSent, [
      [0, 1, 0, 1, 5, 0, 0, 105, 0, 205],
      [0, 1, 0, 2, 5, 0, 0, 110, 0, 210],
    ]);

    // 按下左键（mask=1 边沿）→ epoch=2, seq 重置 0，走 input。
    mux.sendPointer(1, 110, 210);
    expect(peer.inputSent.last, [0x45, 0, 2, 5, 1, 0, 110, 0, 210]);

    // 拖拽移动（mask=1 同值）→ epoch=2, seq=1 走 motion。
    mux.sendPointer(1, 120, 220);
    expect(peer.motionSent.last, [0, 2, 0, 1, 5, 1, 0, 120, 0, 220]);

    // motion 通道关闭后，移动回落到 input（保持 epoch=2）。
    peer.motionOpen = false;
    mux.sendPointer(1, 130, 230);
    expect(peer.inputSent.last, [0x45, 0, 2, 5, 1, 0, 130, 0, 230]);

    // 坐标夹紧到 0..0xFFFF。
    mux.sendPointer(0, -5, 70000);
    expect(peer.inputSent.last, [0x45, 0, 3, 5, 0, 0, 0, 0xff, 0xff]);

    // 直连期间 controlIncoming 持续绕开视频帧直接吐出。
    final liveConfig = _frame(1, const [0x7b, 0x7d]);
    peer.emitControl(liveConfig);
    await _pumpUntil(() => frames.length == 2);
    expect(_frameBytes(frames.last), _frameBytes(liveConfig));
  });
}

class _FakeMultiChannelPeer extends _FakePeer implements MultiChannelRtcPeer {
  final _controlIncoming = StreamController<Uint8List>.broadcast();
  bool inputOpen = false;
  bool motionOpen = false;
  final List<Uint8List> inputSent = <Uint8List>[];
  final List<Uint8List> motionSent = <Uint8List>[];

  @override
  bool get isInputOpen => inputOpen;

  @override
  bool get isMotionOpen => motionOpen;

  @override
  Stream<Uint8List> get controlIncoming => _controlIncoming.stream;

  @override
  void sendInput(Uint8List bytes) => inputSent.add(bytes);

  @override
  void sendMotion(Uint8List bytes) => motionSent.add(bytes);

  void openAll() {
    inputOpen = true;
    motionOpen = true;
    openChannel();
  }

  void emitControl(Uint8List bytes) => _controlIncoming.add(bytes);

  @override
  Future<void> close() async {
    inputOpen = false;
    motionOpen = false;
    await _controlIncoming.close();
    await super.close();
  }
}
