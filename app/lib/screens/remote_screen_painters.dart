part of 'remote_screen_screen.dart';

class _ScreenPainter extends CustomPainter {
  _ScreenPainter(this.image);

  final ui.Image image;

  @override
  void paint(Canvas canvas, Size size) {
    final src = Rect.fromLTWH(
      0,
      0,
      image.width.toDouble(),
      image.height.toDouble(),
    );
    canvas.drawImageRect(image, src, Offset.zero & size, Paint());
  }

  @override
  bool shouldRepaint(_ScreenPainter oldDelegate) =>
      !identical(oldDelegate.image, image);
}

/// 本地光标 / 落点标记（源画面像素）。[arrow] = 来自悬浮操作台（画箭头），
/// 否则来自舞台上的直接触摸（画落点圈）。
class _CursorMark {
  const _CursorMark(this.pos, this.pressed, {this.arrow = false});
  final Offset pos;
  final bool pressed;
  final bool arrow;

  @override
  bool operator ==(Object other) =>
      other is _CursorMark &&
      other.pos == pos &&
      other.pressed == pressed &&
      other.arrow == arrow;

  @override
  int get hashCode => Object.hash(pos, pressed, arrow);
}

/// 触摸模式画一个落点圈；操作台画箭头光标。
class _CursorPainter extends CustomPainter {
  _CursorPainter(this.mark, this.srcW, this.srcH);
  final _CursorMark? mark;
  final double srcW;
  final double srcH;

  @override
  void paint(Canvas canvas, Size size) {
    final m = mark;
    if (m == null || srcW <= 0 || srcH <= 0) return;
    final p = Offset(
      m.pos.dx / srcW * size.width,
      m.pos.dy / srcH * size.height,
    );
    const accent = Color(0xFF4da3ff);
    if (m.arrow) {
      final path = Path()
        ..moveTo(p.dx, p.dy)
        ..lineTo(p.dx, p.dy + 18)
        ..lineTo(p.dx + 4.5, p.dy + 14)
        ..lineTo(p.dx + 8, p.dy + 21)
        ..lineTo(p.dx + 10.5, p.dy + 20)
        ..lineTo(p.dx + 7, p.dy + 13)
        ..lineTo(p.dx + 12.5, p.dy + 13)
        ..close();
      canvas.drawPath(
        path,
        Paint()..color = m.pressed ? accent : const Color(0xFFFFFFFF),
      );
      canvas.drawPath(
        path,
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeWidth = 1.2
          ..color = const Color(0xFF10141c),
      );
      return;
    }
    if (m.pressed) {
      canvas.drawCircle(p, 16, Paint()..color = accent.withValues(alpha: 0.28));
    }
    canvas.drawCircle(
      p,
      16,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 2
        ..color = accent,
    );
  }

  @override
  bool shouldRepaint(_CursorPainter old) => old.mark != mark;
}

/// 放大取景器：把指针附近的源画面按 2.4× 画进一个圆里。
class _LoupePainter extends CustomPainter {
  _LoupePainter(this.image, this.at, this.srcW, this.srcH, this.zoom);

  final ui.Image image;
  final Offset at;
  final double srcW;
  final double srcH;

  /// 逻辑像素 / 源像素。由页面按当前舞台倍率算（见 `_loupeOverlay`）。
  final double zoom;

  @override
  void paint(Canvas canvas, Size size) {
    if (srcW <= 0 || srcH <= 0) return;
    final radius = math.min(size.width, size.height) / 2;
    final center = Offset(size.width / 2, size.height / 2);
    canvas.save();
    canvas.clipPath(
      Path()..addOval(Rect.fromCircle(center: center, radius: radius)),
    );
    final span = radius * 2 / zoom;
    final src = Rect.fromCenter(center: at, width: span, height: span);
    // 边缘处让源矩形留在画面里，取景器不出现黑角。
    final clamped = Rect.fromLTWH(
      src.left.clamp(0.0, math.max(0.0, srcW - span)),
      src.top.clamp(0.0, math.max(0.0, srcH - span)),
      math.min(span, srcW),
      math.min(span, srcH),
    );
    canvas.drawImageRect(
      image,
      clamped,
      Rect.fromCircle(center: center, radius: radius),
      Paint()..filterQuality = FilterQuality.medium,
    );
    canvas.restore();
    canvas.drawCircle(
      center,
      radius - 1,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 2
        ..color = const Color(0xCC4da3ff),
    );
    // 十字准星：圆心就是将要落下的那个点。
    final hair = Paint()
      ..color = const Color(0xCC4da3ff)
      ..strokeWidth = 1;
    canvas.drawLine(
      center - const Offset(9, 0),
      center + const Offset(9, 0),
      hair,
    );
    canvas.drawLine(
      center - const Offset(0, 9),
      center + const Offset(0, 9),
      hair,
    );
  }

  @override
  bool shouldRepaint(_LoupePainter old) =>
      !identical(old.image, image) || old.at != at || old.zoom != zoom;
}
