import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' show Offset, Rect, Size;

/// 同一协调器决定本地查看或远端输入（对齐 UU 远程）：
/// - 触控模式：单指轻点左键单击，单指直接滑动平移视野，长按 260ms 立即按下左键进入拖动；
///   双指轻点在第一根手指位置触发右键，双指平行滑动滚动，双指捏合缩放。
/// - 鼠标模式：单指相对移动光标，轻点单击，长按后滑动拖动；双指轻点在光标处右击。
/// - 双指分类锁定到全部抬起，不按倍率切换。
/// local 是内容坐标，global 是未变换的触控面坐标（舞台使用视口坐标）。
enum RemoteTouchMode { direct, trackpad }

enum RemoteTouchAction { none, drag, scroll, rightClick }

enum _Gesture { idle, pending, pan, cursor, armed, drag, multi, blocked }

class RemoteTouchController {
  RemoteTouchController({
    required this.onPointer,
    this.onCursor,
    this.onHold,
    this.onRightUsed,
    this.onAction,
    this.onPan,
    this.onPinch,
    this.holdDelay = const Duration(milliseconds: 260),
    this.heartbeatInterval = const Duration(seconds: 3),
    this.moveInterval = const Duration(milliseconds: 8),
    this.tapMax = const Duration(milliseconds: 300),
    this.slop = 14.0,
    this.scrollStep = 24.0,
  });

  final void Function(int mask, int x, int y) onPointer;
  final void Function(Offset? source, bool pressed)? onCursor;
  final void Function()? onHold;
  final void Function()? onRightUsed;
  final void Function(RemoteTouchAction action)? onAction;
  final void Function(Offset delta)? onPan;
  final void Function(double ratio, Offset previousCenter, Offset center)?
  onPinch;
  final Duration holdDelay, heartbeatInterval, moveInterval, tapMax;
  final double slop, scrollStep;
  RemoteTouchMode mode = RemoteTouchMode.direct;
  bool rightOnce = false;
  bool inputEnabled = true;
  Size display = Size.zero;
  Size source = Size.zero;
  double viewScale = 1;
  Rect? visible;
  double motionGain = 0;
  double _sensitivity = 1.0;
  double get sensitivity => _sensitivity;
  set sensitivity(double value) =>
      _sensitivity = value.clamp(0.4, 2.5).toDouble();
  Offset cursor = Offset.zero;
  bool _cursorInitialized = false;
  double _emaSpeed = 0;
  bool get scrolling => _scrolling;
  bool get dragging => _pressed || _externalHeld;
  bool get active => _pts.isNotEmpty || dragging;
  bool get dragReady => _state == _Gesture.armed;
  bool get _ready =>
      display.width > 0 &&
      display.height > 0 &&
      source.width > 0 &&
      source.height > 0;

  final Map<int, _Pt> _pts = {};
  _Gesture _state = _Gesture.idle;
  Offset _downLocal = Offset.zero, _downGlobal = Offset.zero;
  Offset _lastGlobal = Offset.zero, _lastSrc = Offset.zero;
  Duration _lastT = Duration.zero;
  bool _eligible = false, _pressed = false, _externalHeld = false;
  bool _scrolling = false, _pinching = false, _tapCandidate = false;
  bool _multiEnding = false;
  bool _tapSuppressed = false;
  bool get movingCursor =>
      mode == RemoteTouchMode.trackpad &&
      _pts.length == 1 &&
      (_state == _Gesture.cursor || _state == _Gesture.drag);
  Offset _c0 = Offset.zero, _lastC = Offset.zero, _scrollAt = Offset.zero;
  Offset _multiTapAt = Offset.zero;
  double _d0 = 0, _lastD = 0, _scrollAcc = 0;
  Duration _multiStart = Duration.zero;
  Duration? _lastSentAt;
  _Move? _pending;
  Timer? _holdTimer, _beatTimer, _flushTimer, _fadeTimer, _multiTimer;
  final Set<int> _multiMoved = {};

  void seedCursor(Offset position) {
    cursor = _clampSource(position);
    _cursorInitialized = true;
  }

  void _ensureCursor() {
    if (!_cursorInitialized) {
      cursor = visible?.center ?? Offset(source.width / 2, source.height / 2);
      _cursorInitialized = true;
    }
    cursor = _clampSource(cursor);
  }

  void down(int id, Offset local, Offset global, Duration t) {
    if (!_ready) return;
    _fadeTimer?.cancel();
    _emaSpeed = 0;
    final inside = (Offset.zero & display).contains(local);
    _pts[id] = _Pt(local, global, inside);
    if (_state == _Gesture.blocked) return;
    if (_multiEnding) {
      _block();
      return;
    }
    if (_pts.length > 2 || (_pts.length == 2 && dragging)) {
      _block();
      return;
    }
    if (_pts.length == 2) {
      _holdTimer?.cancel();
      _tapCandidate = _state == _Gesture.pending;
      _state = _Gesture.multi;
      _eligible =
          inputEnabled &&
          (mode == RemoteTouchMode.trackpad ||
              _pts.values.every((p) => p.inside));
      final pair = _pts.values.toList();
      _d0 = _lastD = (pair[0].global - pair[1].global).distance;
      _c0 = _lastC = (pair[0].global + pair[1].global) / 2;
      _multiTapAt = _toSource(_downLocal);
      _scrollAt = mode == RemoteTouchMode.trackpad
          ? cursor
          : _toSource((pair[0].local + pair[1].local) / 2);
      _multiStart = t;
      _multiMoved.clear();
      _scrolling = _pinching = false;
      _scrollAcc = 0;
      onCursor?.call(null, false);
      return;
    }
    _state = _Gesture.pending;
    _multiEnding = false;
    _tapSuppressed = _externalHeld;
    _eligible = inputEnabled && (mode == RemoteTouchMode.trackpad || inside);
    _downLocal = local;
    _downGlobal = _lastGlobal = global;
    _lastT = t;
    _lastSentAt = null;
    if (mode == RemoteTouchMode.trackpad) _ensureCursor();
    _lastSrc = mode == RemoteTouchMode.direct ? _toSource(local) : cursor;
    if (_eligible) {
      onCursor?.call(_lastSrc, _externalHeld);
      if (!_externalHeld && !(mode == RemoteTouchMode.direct && rightOnce)) {
        _holdTimer = Timer(holdDelay, () {
          if (_state != _Gesture.pending ||
              _pts.length != 1 ||
              !inputEnabled) {
            return;
          }
          if (mode == RemoteTouchMode.direct) {
            _state = _Gesture.drag;
            _pressed = true;
            _lastSrc = _toSource(_downLocal);
            onPointer(1, _lastSrc.dx.round(), _lastSrc.dy.round());
            _ensureHeartbeat();
            onCursor?.call(_lastSrc, true);
            onHold?.call();
            onAction?.call(RemoteTouchAction.drag);
          } else {
            _state = _Gesture.armed;
            onCursor?.call(_lastSrc, true);
            onHold?.call();
            onAction?.call(RemoteTouchAction.drag);
          }
        });
      }
    }
  }

  void move(int id, Offset local, Offset global, Duration t) {
    final p = _pts[id];
    if (p == null || !_ready || _state == _Gesture.blocked) return;
    p.local = local;
    p.global = global;
    if (_state == _Gesture.multi) {
      if (_pts.length != 2) return;
      _multiMoved.add(id);
      // 两指事件不是原子到达；先收齐一帧样本，避免平行滑动首个事件像捏合。
      if (_scrolling || _pinching || _multiMoved.length == 2) {
        _multiTimer?.cancel();
        _multiTimer = null;
        _multiMove();
      } else {
        _multiTimer ??= Timer(const Duration(milliseconds: 24), () {
          _multiTimer = null;
          if (_state == _Gesture.multi && !_multiEnding) _multiMove();
        });
      }
      return;
    }
    if (_state == _Gesture.pending || _state == _Gesture.armed) {
      if ((global - _downGlobal).distance <= slop) return;
      _holdTimer?.cancel();
      if (_eligible && _state == _Gesture.armed) {
        _state = _Gesture.drag;
        _pressed = true;
        _lastSrc = cursor;
        onPointer(1, _lastSrc.dx.round(), _lastSrc.dy.round());
        _ensureHeartbeat();
        onAction?.call(RemoteTouchAction.drag);
      } else {
        _state = mode == RemoteTouchMode.direct || !inputEnabled
            ? _Gesture.pan
            : _Gesture.cursor;
        if (_state == _Gesture.pan) {
          onCursor?.call(null, false);
        }
      }
    }
    if (_state == _Gesture.pan) {
      onPan?.call(global - _lastGlobal);
    } else if (mode == RemoteTouchMode.direct) {
      _lastSrc = _toSource(local);
      _queue(1, _lastSrc, t);
      onCursor?.call(_lastSrc, true);
    } else if (_eligible) {
      final delta = global - _lastGlobal;
      final rawDt = (t - _lastT).inMicroseconds / 1e6;
      final dt = rawDt.clamp(0.006, 0.050).toDouble();
      final instSpeed = delta.distance / dt;
      _emaSpeed = _emaSpeed == 0
          ? instSpeed
          : _emaSpeed * 0.65 + instSpeed * 0.35;
      final base = motionGain > 0
          ? motionGain * _sensitivity
          : math.min(source.width / display.width, 2.2) *
                _sensitivity /
                math.max(0.5, viewScale);
      final gain = base * _pointerCurve(_emaSpeed);
      cursor = _clampSource(cursor + delta * gain);
      _lastSrc = cursor;
      _queue(dragging ? 1 : 0, cursor, t);
      onCursor?.call(cursor, dragging);
    }
    _lastGlobal = global;
    _lastT = t;
  }

  void up(int id, Offset local, Offset global, Duration t) {
    if (!_pts.containsKey(id)) return;
    // 松手坐标可能比最后一个 move 更新，最后一个按住样本必须先于 up。
    if ((_state == _Gesture.drag || _state == _Gesture.cursor) &&
        global != _lastGlobal) {
      move(id, local, global, t);
    }
    _pts.remove(id);
    _holdTimer?.cancel();
    if (_state == _Gesture.multi || _state == _Gesture.blocked) {
      _multiTimer?.cancel();
      _multiTimer = null;
      _multiEnding = true;
      if (_pts.isEmpty) {
        if (_state == _Gesture.multi &&
            _eligible &&
            _tapCandidate &&
            t - _multiStart <= tapMax) {
          if (mode == RemoteTouchMode.trackpad) {
            clickRight();
          } else {
            _click(_multiTapAt, forceRight: true);
            onCursor?.call(_multiTapAt, false);
            _fade();
          }
        } else if (_scrolling) {
          onAction?.call(RemoteTouchAction.none);
        }
        _state = _Gesture.idle;
        _multiEnding = false;
        _scrolling = _pinching = false;
      }
      return;
    }
    _flush(t);
    _cancelFlush();
    final wasPan = _state == _Gesture.pan;
    if (_pressed) {
      _pressed = false;
      if (!_externalHeld) _sendRelease();
      onAction?.call(RemoteTouchAction.none);
    } else if ((_state == _Gesture.pending || _state == _Gesture.armed) &&
        _eligible &&
        !_externalHeld &&
        !_tapSuppressed) {
      if (_state == _Gesture.armed) {
        onAction?.call(RemoteTouchAction.none);
      }
      _click(mode == RemoteTouchMode.direct ? _toSource(_downLocal) : cursor);
    }
    _state = _Gesture.idle;
    if (!_externalHeld) _stopHeartbeat();
    if (mode == RemoteTouchMode.direct) {
      if (_eligible && !wasPan) {
        _fade();
      } else {
        onCursor?.call(null, false);
      }
    } else {
      onCursor?.call(cursor, dragging);
    }
  }

  void _multiMove() {
    if (_pts.length != 2) return;
    final pair = _pts.values.toList();
    final d = (pair[0].global - pair[1].global).distance;
    final c = (pair[0].global + pair[1].global) / 2;
    if (!_scrolling && !_pinching) {
      final dd = (d - _d0).abs(), dc = (c - _c0).distance;
      if (math.max(dd, dc) < 12.0) return;
      if (!_eligible) {
        _tapCandidate = false;
        _pinching = true;
      } else if (dd > dc * 1.4) {
        if (dd < 14.0) return;
        _tapCandidate = false;
        _pinching = true;
      } else {
        _tapCandidate = false;
        _scrolling = true;
        onAction?.call(RemoteTouchAction.scroll);
      }
    }
    if (_pinching) {
      const minPinchSpan = 72.0;
      final baseSpan = math.max(_lastD, minPinchSpan);
      final rawRatio = (baseSpan + (d - _lastD)) / baseSpan;
      final ratio = rawRatio.clamp(0.85, 1.22).toDouble();
      onPinch?.call(ratio, _lastC, c);
    } else {
      _scrollAcc += c.dy - _lastC.dy;
      _emitScroll(_scrollAt);
    }
    _lastC = c;
    _lastD = d;
  }

  void scrollBy(double dy) {
    if (!inputEnabled || !_ready || dragging || _pts.isNotEmpty) return;
    _ensureCursor();
    _scrollAcc += dy;
    _emitScroll(cursor);
  }

  void endScroll() => _scrollAcc = 0;

  void _emitScroll(Offset at) {
    if (!inputEnabled) return;
    while (_scrollAcc.abs() >= scrollStep) {
      final up = _scrollAcc > 0;
      _scrollAcc += up ? -scrollStep : scrollStep;
      onPointer(up ? 8 : 16, at.dx.round(), at.dy.round());
      onPointer(0, at.dx.round(), at.dy.round());
    }
  }

  /// 按钮持有左键；与同控制器的单指移动组合，普通手势抬起不释放按钮。
  void holdLeft(bool held) {
    if (held == _externalHeld ||
        !_ready ||
        (held && (!inputEnabled || _pressed))) {
      return;
    }
    _ensureCursor();
    _flush(_lastT);
    _cancelFlush();
    _externalHeld = held;
    if (held && _pts.isNotEmpty) _tapSuppressed = true;
    _lastSrc = cursor;
    onPointer(held ? 1 : 0, cursor.dx.round(), cursor.dy.round());
    if (held) {
      _ensureHeartbeat();
    } else {
      _stopHeartbeat();
    }
    onAction?.call(held ? RemoteTouchAction.drag : RemoteTouchAction.none);
    onCursor?.call(cursor, held);
  }

  void clickRight() {
    if (!inputEnabled || !_ready || dragging || _pts.isNotEmpty) return;
    _ensureCursor();
    _click(cursor, forceRight: true);
  }

  void _click(Offset s, {bool forceRight = false}) {
    final right = forceRight || rightOnce;
    if (rightOnce) {
      rightOnce = false;
      onRightUsed?.call();
    }
    onPointer(right ? 4 : 1, s.dx.round(), s.dy.round());
    onPointer(0, s.dx.round(), s.dy.round());
    if (right) {
      onAction?.call(RemoteTouchAction.rightClick);
    }
  }

  void _sendRelease() => onPointer(0, _lastSrc.dx.round(), _lastSrc.dy.round());

  void _block() {
    _holdTimer?.cancel();
    _multiTimer?.cancel();
    _multiTimer = null;
    _cancelFlush();
    if (dragging) _sendRelease();
    _pressed = _externalHeld = false;
    _stopHeartbeat();
    _state = _Gesture.blocked;
    _tapCandidate = false;
    onAction?.call(RemoteTouchAction.none);
    onCursor?.call(null, false);
  }

  void cancel(int id) {
    if (!_pts.containsKey(id)) return;
    _block();
    _pts.remove(id);
    if (_pts.isEmpty) {
      _state = _Gesture.idle;
      _multiEnding = false;
    }
  }

  void finish() {
    _flush(_lastT);
    reset();
  }

  void reset() {
    _block();
    _fadeTimer?.cancel();
    _pts.clear();
    _state = _Gesture.idle;
    _multiEnding = false;
    _scrolling = _pinching = false;
    _scrollAcc = 0;
    _emaSpeed = 0;
    onAction?.call(RemoteTouchAction.none);
  }

  void _ensureHeartbeat() {
    _beatTimer ??= Timer.periodic(heartbeatInterval, (_) {
      if (dragging) {
        onPointer(1, _lastSrc.dx.round(), _lastSrc.dy.round());
      } else {
        _stopHeartbeat();
      }
    });
  }

  void _stopHeartbeat() {
    _beatTimer?.cancel();
    _beatTimer = null;
  }

  void _queue(int mask, Offset s, Duration t) {
    _pending = _Move(mask, s);
    final last = _lastSentAt;
    if (last == null || t - last >= moveInterval) {
      _flushTimer?.cancel();
      _flushTimer = null;
      _flush(t);
    } else {
      _flushTimer ??= Timer(moveInterval, () {
        _flushTimer = null;
        _flush(null);
      });
    }
  }

  void _flush(Duration? t) {
    final m = _pending;
    if (m == null) return;
    _pending = null;
    _lastSentAt = t;
    onPointer(m.mask, m.pos.dx.round(), m.pos.dy.round());
  }

  void _cancelFlush() {
    _flushTimer?.cancel();
    _flushTimer = null;
    _pending = null;
  }

  void _fade() {
    onCursor?.call(_lastSrc, false);
    _fadeTimer?.cancel();
    _fadeTimer = Timer(const Duration(milliseconds: 600), () {
      onCursor?.call(null, false);
    });
  }

  Offset _toSource(Offset local) => Offset(
    (local.dx / display.width * source.width).clamp(0.0, source.width - 1),
    (local.dy / display.height * source.height).clamp(0.0, source.height - 1),
  );

  /// 只夹在源画面内（拖拽中用）：不许走到画面外，但允许走出当前可见块，
  /// 页面会在靠近边缘时自动平移视角。
  Offset _clampSource(Offset c) => Offset(
    _within(c.dx, 0, source.width - 1),
    _within(c.dy, 0, source.height - 1),
  );

  static double _within(double v, double lo, double hi) =>
      v < lo ? lo : (v > hi ? hi : v);

  /// 类 MacBook 触控板 S 曲线：慢速精调阻尼、中速线性 1:1、快甩温和提速。
  static double _pointerCurve(double speed) {
    if (speed < 120) {
      return 0.72 + 0.28 * (speed / 120);
    }
    if (speed <= 500) return 1.0;
    return 1.0 + math.min(0.45, (speed - 500) / 1800);
  }
}

class _Pt {
  _Pt(this.local, this.global, this.inside);
  Offset local;
  Offset global;
  final bool inside;
}

class _Move {
  const _Move(this.mask, this.pos);
  final int mask;
  final Offset pos;
}
