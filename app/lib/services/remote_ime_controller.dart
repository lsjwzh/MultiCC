import 'package:flutter/widgets.dart';

/// 系统输入法的小缓冲。保留预编辑，确认后才传到远端；哨兵用于接收空缓冲退格。
/// 不保留已发送内容，因此切换远端输入框不会把本地旧文字当作待编辑文档。
class RemoteImeController extends TextEditingController {
  RemoteImeController({required this.onText, required this.onBackspace})
    : super.fromValue(emptyValue) {
    addListener(_changed);
  }

  static const sentinel = '\u200b';
  static const emptyValue = TextEditingValue(
    text: sentinel,
    selection: TextSelection.collapsed(offset: 1),
  );
  final ValueChanged<String> onText;
  final VoidCallback onBackspace;
  bool _enabled = false;
  bool _updating = false;
  bool _wasComposing = false;

  bool get enabled => _enabled;
  set enabled(bool enabled) {
    if (_enabled == enabled) return;
    _enabled = enabled;
    clearPending();
  }

  void clearPending() {
    _updating = true;
    _wasComposing = false;
    value = emptyValue;
    _updating = false;
  }

  void _changed() {
    if (_updating) return;
    if (!_enabled) {
      clearPending();
      return;
    }
    final current = value;
    if (current.composing.isValid && !current.composing.isCollapsed) {
      _wasComposing = true;
      return;
    }
    final wasComposing = _wasComposing;
    _wasComposing = false;
    if (current.text == sentinel) {
      if (current.selection != emptyValue.selection) clearPending();
      return;
    }
    final committed = current.text.startsWith(sentinel)
        ? current.text.substring(sentinel.length)
        : current.text;
    clearPending();
    if (committed.isNotEmpty) {
      onText(committed);
    } else if (!wasComposing) {
      onBackspace();
    }
  }
}
