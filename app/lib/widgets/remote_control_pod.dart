import 'dart:async';

import 'package:flutter/material.dart';

const double remotePodPad = 148;

enum RemotePodCorner { topLeft, topRight, bottomLeft, bottomRight }

class RemoteControlPod extends StatefulWidget {
  const RemoteControlPod({
    super.key,
    required this.viewport,
    required this.padding,
    required this.corner,
    required this.onCorner,
    required this.onPointerDown,
    required this.onPointerMove,
    required this.onPointerUp,
    required this.onPointerCancel,
    required this.controls,
    this.held = false,
    this.padLabel,
    this.dragLabel,
    this.idleOpacity = 0.4,
  });

  /// 可放置区域（整块幕布，含安全区）。
  final Size viewport;
  final EdgeInsets padding;

  /// 停靠角；松手后按圆盘中心就近吸附。
  final RemotePodCorner corner;
  final ValueChanged<RemotePodCorner> onCorner;

  final void Function(int pointer, Offset global, Duration timeStamp)
  onPointerDown;
  final void Function(int pointer, Offset global, Duration timeStamp)
  onPointerMove;
  final void Function(int pointer, Duration timeStamp) onPointerUp;

  final void Function(int pointer) onPointerCancel;
  final Widget controls;
  final bool held;

  final String? padLabel;
  final String? dragLabel;

  /// 静止时的透明度。
  final double idleOpacity;

  @override
  State<RemoteControlPod> createState() => _RemoteControlPodState();
}

class _RemoteControlPodState extends State<RemoteControlPod> {
  /// 拖动中的临时位移（相对停靠位置）。松手吸附后清零。
  Offset _drag = Offset.zero;
  bool _dragging = false;
  bool _idle = false;
  Timer? _idleTimer;

  double get _padSize =>
      (widget.viewport.height - widget.padding.vertical - 138).clamp(
        44.0,
        remotePodPad,
      );
  Size get _size => Size(remotePodPad, _padSize + 26 + 88);

  @override
  void initState() {
    super.initState();
    _armIdle();
  }

  @override
  void dispose() {
    _idleTimer?.cancel();
    super.dispose();
  }

  void _armIdle() {
    _idleTimer?.cancel();
    _idleTimer = Timer(const Duration(seconds: 3), () {
      if (mounted && !_dragging) setState(() => _idle = true);
    });
  }

  void _wake() {
    if (_idle) setState(() => _idle = false);
    _armIdle();
  }

  /// 停靠位置（左上角），按安全区与视口夹取。
  Offset _base() {
    final p = widget.padding;
    final vp = widget.viewport;
    final left = p.left + 12;
    final right = vp.width - p.right - 12 - _size.width;
    final top = p.top + 12;
    final bottom = vp.height - p.bottom - 12 - _size.height;
    final x =
        widget.corner == RemotePodCorner.topLeft ||
            widget.corner == RemotePodCorner.bottomLeft
        ? left
        : right;
    final y =
        widget.corner == RemotePodCorner.topLeft ||
            widget.corner == RemotePodCorner.topRight
        ? top
        : bottom;
    return Offset(x, y);
  }

  Offset _clampToViewport(Offset at) {
    final p = widget.padding;
    final vp = widget.viewport;
    final minX = p.left + 4.0;
    final maxX = vp.width - p.right - 4.0 - _size.width;
    final minY = p.top + 4.0;
    final maxY = vp.height - p.bottom - 4.0 - _size.height;
    return Offset(
      at.dx.clamp(minX, maxX < minX ? minX : maxX),
      at.dy.clamp(minY, maxY < minY ? minY : maxY),
    );
  }

  void _endDrag() {
    final box = _clampToViewport(_base() + _drag);
    final center = box + Offset(_size.width / 2, _size.height / 2);
    final right = center.dx > widget.viewport.width / 2;
    final bottom = center.dy > widget.viewport.height / 2;
    final corner = right
        ? (bottom ? RemotePodCorner.bottomRight : RemotePodCorner.topRight)
        : (bottom ? RemotePodCorner.bottomLeft : RemotePodCorner.topLeft);
    setState(() {
      _dragging = false;
      _drag = Offset.zero;
    });
    if (corner != widget.corner) widget.onCorner(corner);
    _armIdle();
  }

  Widget _grip() {
    return Semantics(
      label: widget.dragLabel,
      child: GestureDetector(
        key: const ValueKey('rs-pod-grip'),
        behavior: HitTestBehavior.opaque,
        onPanStart: (_) {
          _wake();
          setState(() => _dragging = true);
        },
        onPanUpdate: (d) {
          _wake();
          setState(() => _drag += d.delta);
        },
        onPanEnd: (_) => _endDrag(),
        onPanCancel: _endDrag,
        child: SizedBox(
          height: 20,
          width: _size.width,
          child: Center(
            child: Container(
              width: 34,
              height: 6,
              decoration: BoxDecoration(
                color: const Color(0x66dce6f1),
                borderRadius: BorderRadius.circular(3),
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _pad() {
    return Semantics(label: widget.padLabel, child: _padSurface());
  }

  Widget _padSurface() {
    return Listener(
      key: const ValueKey('rs-pod-pad'),
      behavior: HitTestBehavior.opaque,
      onPointerDown: (e) {
        _wake();
        widget.onPointerDown(e.pointer, e.position, e.timeStamp);
      },
      onPointerMove: (e) {
        _wake();
        widget.onPointerMove(e.pointer, e.position, e.timeStamp);
      },
      onPointerUp: (e) => widget.onPointerUp(e.pointer, e.timeStamp),
      onPointerCancel: (e) => widget.onPointerCancel(e.pointer),
      child: Container(
        width: remotePodPad,
        height: _padSize,
        decoration: BoxDecoration(
          shape: BoxShape.circle,
          color: const Color(0xCC1f2633),
          border: Border.all(color: const Color(0xFF39445a), width: 1.2),
        ),
        child: Center(
          child: Container(
            width: 54,
            height: 36,
            decoration: BoxDecoration(
              color: const Color(0x3310141c),
              borderRadius: BorderRadius.circular(9),
              border: Border.all(color: const Color(0x5539445a)),
            ),
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final at = _clampToViewport(_base() + _drag);
    return Positioned(
      left: at.dx,
      top: at.dy,
      child: AnimatedOpacity(
        key: const ValueKey('rs-pod'),
        opacity: _idle && !_dragging && !widget.held ? widget.idleOpacity : 1,
        duration: const Duration(milliseconds: 180),
        child: SizedBox(
          width: _size.width,
          height: _size.height,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [_grip(), _pad(), widget.controls],
          ),
        ),
      ),
    );
  }
}
