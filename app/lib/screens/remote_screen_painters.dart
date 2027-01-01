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

/// 触摸模式画一个落点圈；操作台或鼠标模式画箭头光标。
class _CursorPainter extends CustomPainter {
  _CursorPainter(this.mark, this.srcW, this.srcH, {this.viewScale = 1.0});
  final _CursorMark? mark;
  final double srcW;
  final double srcH;
  final double viewScale;

  @override
  void paint(Canvas canvas, Size size) {
    final m = mark;
    if (m == null || srcW <= 0 || srcH <= 0) return;
    final p = Offset(
      m.pos.dx / srcW * size.width,
      m.pos.dy / srcH * size.height,
    );
    const accent = Color(0xFF4da3ff);
    final inv = 1.0 / viewScale.clamp(1.0, 6.0);
    canvas.save();
    canvas.translate(p.dx, p.dy);
    canvas.scale(inv);
    if (m.arrow) {
      final path = Path()
        ..moveTo(0, 0)
        ..lineTo(0, 18)
        ..lineTo(4.5, 14)
        ..lineTo(8, 21)
        ..lineTo(10.5, 20)
        ..lineTo(7, 13)
        ..lineTo(12.5, 13)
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
      canvas.restore();
      return;
    }
    if (m.pressed) {
      canvas.drawCircle(
        Offset.zero,
        24,
        Paint()..color = accent.withValues(alpha: 0.16),
      );
      canvas.drawCircle(
        Offset.zero,
        24,
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeWidth = 1.5
          ..color = accent.withValues(alpha: 0.55),
      );
      canvas.drawCircle(
        Offset.zero,
        12,
        Paint()..color = accent.withValues(alpha: 0.28),
      );
      canvas.drawCircle(
        Offset.zero,
        12,
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeWidth = 2.0
          ..color = accent,
      );
    } else {
      canvas.drawCircle(
        Offset.zero,
        11,
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeWidth = 1.8
          ..color = accent,
      );
    }
    canvas.restore();
  }

  @override
  bool shouldRepaint(_CursorPainter old) =>
      old.mark != mark || old.viewScale != viewScale;
}
