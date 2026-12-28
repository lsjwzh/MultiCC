import 'package:flutter/material.dart';

import '../i18n.dart';

/// 鼠标按钮与移动触控面分开命中，按住左键的手指不参与画面的双指判定。
class RemoteMouseButtons extends StatefulWidget {
  const RemoteMouseButtons({
    super.key,
    required this.held,
    required this.locked,
    required this.onLeft,
    required this.onRight,
    required this.onLock,
    required this.onScroll,
    required this.onScrollEnd,
    required this.onScrollStart,
  });
  final bool held, locked;
  final ValueChanged<bool> onLeft;
  final VoidCallback onRight, onLock, onScrollEnd, onScrollStart;
  final ValueChanged<double> onScroll;

  @override
  State<RemoteMouseButtons> createState() => _RemoteMouseButtonsState();
}

class _RemoteMouseButtonsState extends State<RemoteMouseButtons> {
  int? _leftPointer;
  int? _wheelPointer;

  @override
  Widget build(BuildContext context) {
    return TextButtonTheme(
      data: TextButtonThemeData(
        style: TextButton.styleFrom(
          foregroundColor: const Color(0xff92caff),
          minimumSize: const Size(0, 44),
          padding: const EdgeInsets.symmetric(horizontal: 4),
          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
        ),
      ),
      child: Material(
        color: const Color(0xEC161b26),
        borderRadius: BorderRadius.circular(16),
        child: SizedBox(
          width: 148,
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              Row(
                children: [
                  Expanded(
                    child: Semantics(
                      button: true,
                      label: t('rsMouseLeft'),
                      child: Listener(
                        key: const ValueKey('rs-mouse-left'),
                        behavior: HitTestBehavior.opaque,
                        onPointerDown: (e) {
                          if (_leftPointer != null) return;
                          _leftPointer = e.pointer;
                          widget.onLeft(true);
                        },
                        onPointerUp: (e) => _release(e.pointer),
                        onPointerCancel: (e) => _release(e.pointer),
                        child: SizedBox(
                          height: 44,
                          child: Center(
                            child: Text(
                              t('rsMouseLeft'),
                              style: TextStyle(
                                color: widget.held || widget.locked
                                    ? const Color(0xFF2ba67a)
                                    : const Color(0xFFdce6f1),
                              ),
                            ),
                          ),
                        ),
                      ),
                    ),
                  ),
                  Expanded(
                    child: TextButton(
                      key: const ValueKey('rs-mouse-right'),
                      onPressed: widget.onRight,
                      child: Text(t('rsMouseRight')),
                    ),
                  ),
                ],
              ),
              Row(
                children: [
                  Expanded(
                    child: TextButton(
                      key: const ValueKey('rs-mouse-lock'),
                      onPressed: widget.onLock,
                      child: Text(
                        t(widget.locked ? 'rsMouseRelease' : 'rsMouseLock'),
                      ),
                    ),
                  ),
                  Expanded(
                    child: Semantics(
                      label: t('rsMouseWheel'),
                      child: Listener(
                        key: const ValueKey('rs-mouse-wheel'),
                        behavior: HitTestBehavior.opaque,
                        onPointerDown: (e) {
                          if (_wheelPointer != null) return;
                          _wheelPointer = e.pointer;
                          widget.onScrollStart();
                        },
                        onPointerMove: (e) {
                          if (_wheelPointer == e.pointer) {
                            widget.onScroll(e.delta.dy);
                          }
                        },
                        onPointerUp: (e) => _endWheel(e.pointer),
                        onPointerCancel: (e) => _endWheel(e.pointer),
                        child: SizedBox(
                          height: 44,
                          child: Center(
                            child: Text(
                              '↕ ${t('rsMouseWheel')}',
                              style: const TextStyle(color: Color(0xffdce6f1)),
                            ),
                          ),
                        ),
                      ),
                    ),
                  ),
                ],
              ),
            ],
          ),
        ),
      ),
    );
  }

  void _release(int pointer) {
    if (_leftPointer != pointer) return;
    _leftPointer = null;
    widget.onLeft(false);
  }

  void _endWheel(int pointer) {
    if (_wheelPointer != pointer) return;
    _wheelPointer = null;
    widget.onScrollEnd();
  }
}
