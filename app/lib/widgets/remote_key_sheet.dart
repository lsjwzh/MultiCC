// 输入法和电脑键盘各占一页。输入法沿用手机原生键盘，电脑键盘不叠加系统键盘。
// 面板保持非模态，上方远端画面仍可点击；高度由页面统一让出。
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../i18n.dart';
import '../services/remote_ime_controller.dart';
import '../services/sticky_modifiers.dart';

const Color _kSheetBg = Color(0xFF161b26);
const Color _kLine = Color(0xFF2a3242);
const Color _kText = Color(0xFFdce6f1);
const Color _kMuted = Color(0xFF8a9aab);
const Color _kAccent = Color(0xFF2ba67a);

double remoteKeyPanelHeight({required bool computerKeyboard}) =>
    computerKeyboard ? 288 : 52;

class RemoteKeySheet extends StatefulWidget {
  const RemoteKeySheet({
    super.key,
    required this.ime,
    required this.sticky,
    required this.onSticky,
    required this.onSpec,
    required this.onRepeatStart,
    required this.onRepeatStop,
    required this.specs,
    required this.repeatSpecs,
    required this.remapLabel,
    required this.remapSpec,
    required this.onClose,
    required this.computerKeyboard,
    required this.onMode,
    this.onPaste,
    this.bottomInset = 0,
  });

  final RemoteImeController ime;
  final StickyModifiers sticky;
  final ValueChanged<StickyModifierKey> onSticky;
  final ValueChanged<String> onSpec, onRepeatStart;
  final VoidCallback onRepeatStop;
  final List<List<String>> specs;
  final Set<String> repeatSpecs;
  final String Function(String) remapLabel, remapSpec;
  final VoidCallback onClose;
  final bool computerKeyboard;
  final ValueChanged<bool> onMode;
  final VoidCallback? onPaste;
  final double bottomInset;

  @override
  State<RemoteKeySheet> createState() => _RemoteKeySheetState();
}

class _RemoteKeySheetState extends State<RemoteKeySheet> {
  final FocusNode _imeFocus = FocusNode();
  int? _repeatPointer;

  @override
  void initState() {
    super.initState();
    _syncFocus();
  }

  @override
  void didUpdateWidget(RemoteKeySheet oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.computerKeyboard != widget.computerKeyboard) _syncFocus();
  }

  void _syncFocus() {
    if (widget.computerKeyboard || !widget.ime.enabled) {
      _imeFocus.unfocus();
    } else {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted && !widget.computerKeyboard && widget.ime.enabled) {
          _imeFocus.requestFocus();
          SystemChannels.textInput.invokeMethod<void>('TextInput.show');
        }
      });
    }
  }

  void _selectMode(bool computer) {
    if (computer) {
      // 先停止接收，再清除焦点，避免系统收键盘时补交未确认的候选。
      widget.ime.enabled = false;
      _imeFocus.unfocus();
    }
    _repeatPointer = null;
    widget.onRepeatStop();
    widget.onMode(computer);
    if (!computer) _syncFocus();
  }

  @override
  void dispose() {
    _imeFocus.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: EdgeInsets.only(bottom: widget.bottomInset),
      child: DecoratedBox(
        decoration: const BoxDecoration(
          color: _kSheetBg,
          border: Border(top: BorderSide(color: _kLine)),
          borderRadius: BorderRadius.vertical(top: Radius.circular(16)),
        ),
        child: LayoutBuilder(
          builder: (context, constraints) => Column(
            children: [
              SizedBox(
                height: 52,
                child: Row(
                  children: [
                    Expanded(
                      child: _tab('rs-ime-tab', t('rsInputMethod'), false),
                    ),
                    Expanded(
                      child: _tab(
                        'rs-computer-tab',
                        t('rsComputerKeyboard'),
                        true,
                      ),
                    ),
                    if (widget.onPaste != null)
                      IconButton(
                        key: const ValueKey('rs-key-paste'),
                        tooltip: t('rsKeyPaste'),
                        onPressed: widget.onPaste,
                        icon: const Icon(Icons.content_paste_rounded, size: 19),
                        color: _kMuted,
                      ),
                    IconButton(
                      key: const ValueKey('rs-key-close'),
                      tooltip: t('rsCollapse'),
                      onPressed: () {
                        widget.ime.enabled = false;
                        widget.onRepeatStop();
                        _imeFocus.unfocus();
                        widget.onClose();
                      },
                      icon: const Icon(Icons.cancel_rounded),
                      color: _kMuted,
                    ),
                  ],
                ),
              ),
              if (!widget.computerKeyboard)
                // 保持原生输入连接但不放置第二个可见编辑框。中文预编辑由系统候选栏显示。
                SizedBox(
                  height: 0,
                  child: OverflowBox(
                    alignment: Alignment.topLeft,
                    maxHeight: 1,
                    minHeight: 1,
                    child: Opacity(
                      opacity: 0,
                      child: ExcludeSemantics(
                        child: IgnorePointer(
                          child: TextField(
                            key: const ValueKey('rs-ime-input'),
                            controller: widget.ime,
                            focusNode: _imeFocus,
                            keyboardType: TextInputType.multiline,
                            textInputAction: TextInputAction.newline,
                            maxLines: null,
                            autocorrect: false,
                            enableSuggestions: false,
                            smartDashesType: SmartDashesType.disabled,
                            smartQuotesType: SmartQuotesType.disabled,
                            enableInteractiveSelection: false,
                            showCursor: false,
                            onTapOutside: (_) {},
                            onEditingComplete: () {},
                            decoration: null,
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
              if (widget.computerKeyboard && constraints.maxHeight >= 100) ...[
                SizedBox(
                  height: 48,
                  child: SingleChildScrollView(
                    scrollDirection: Axis.horizontal,
                    padding: const EdgeInsets.symmetric(horizontal: 10),
                    child: Row(
                      children: [
                        for (final chip in StickyModifiers.definitions)
                          _mod(chip),
                      ],
                    ),
                  ),
                ),
                Expanded(
                  child: SingleChildScrollView(
                    padding: const EdgeInsets.fromLTRB(10, 4, 10, 8),
                    child: Align(
                      alignment: Alignment.topLeft,
                      child: Wrap(
                        spacing: 6,
                        runSpacing: 4,
                        children: [
                          for (final spec in widget.specs) _specChip(spec),
                        ],
                      ),
                    ),
                  ),
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }

  Widget _tab(String key, String label, bool computer) {
    final selected = widget.computerKeyboard == computer;
    return Semantics(
      selected: selected,
      child: TextButton(
        key: ValueKey(key),
        onPressed: () => _selectMode(computer),
        style: TextButton.styleFrom(
          foregroundColor: selected ? _kAccent : _kText,
        ),
        child: Container(
          padding: const EdgeInsets.symmetric(vertical: 5),
          decoration: BoxDecoration(
            border: Border(
              bottom: BorderSide(
                color: selected ? _kAccent : Colors.transparent,
                width: 2,
              ),
            ),
          ),
          child: Text(
            label,
            maxLines: 1,
            style: const TextStyle(fontSize: 15, fontWeight: FontWeight.w600),
          ),
        ),
      ),
    );
  }

  Widget _mod(StickyModifierKey chip) {
    final state = widget.sticky.stateOf(chip.id);
    final lit = state != StickyModifierState.off;
    return Padding(
      padding: const EdgeInsets.only(right: 4),
      child: OutlinedButton(
        style: OutlinedButton.styleFrom(
          foregroundColor: lit && state == StickyModifierState.locked
              ? const Color(0xFF10141c)
              : lit
              ? _kAccent
              : _kText,
          backgroundColor: state == StickyModifierState.locked
              ? _kAccent
              : const Color(0xFF10141c),
          side: BorderSide(color: lit ? _kAccent : _kLine),
          padding: const EdgeInsets.symmetric(horizontal: 10),
          minimumSize: const Size(44, 40),
        ),
        onPressed: () => widget.onSticky(chip),
        child: Text(
          chip.label,
          style: TextStyle(
            fontSize: 13,
            fontWeight: state == StickyModifierState.locked
                ? FontWeight.w700
                : FontWeight.w500,
          ),
        ),
      ),
    );
  }

  Widget _specChip(List<String> spec) {
    final label = widget.remapLabel(spec[0]);
    final normalized = widget.remapSpec(spec[1]);
    if (!widget.repeatSpecs.contains(normalized)) {
      return _key(label, () => widget.onSpec(normalized));
    }
    return Semantics(
      button: true,
      label: label,
      onTap: () => widget.onSpec(normalized),
      child: Listener(
        key: ValueKey('rs-repeat-$normalized'),
        behavior: HitTestBehavior.opaque,
        onPointerDown: (event) {
          if (_repeatPointer != null) return;
          _repeatPointer = event.pointer;
          widget.onRepeatStart(normalized);
        },
        onPointerUp: (event) => _endRepeat(event.pointer),
        onPointerCancel: (event) => _endRepeat(event.pointer),
        child: ExcludeSemantics(child: _key(label, () {})),
      ),
    );
  }

  void _endRepeat(int pointer) {
    if (_repeatPointer != pointer) return;
    _repeatPointer = null;
    widget.onRepeatStop();
  }

  Widget _key(String label, VoidCallback onTap) {
    return OutlinedButton(
      style: OutlinedButton.styleFrom(
        foregroundColor: _kText,
        side: const BorderSide(color: _kLine),
        backgroundColor: const Color(0xFF10141c),
        padding: const EdgeInsets.symmetric(horizontal: 12),
        minimumSize: const Size(44, 40),
      ),
      onPressed: onTap,
      child: Text(label, style: const TextStyle(fontSize: 12.5)),
    );
  }
}

/// 面板收起、但还有粘住的修饰键时，底部那条 32dp 浮条。
class RemoteStickyStrip extends StatelessWidget {
  const RemoteStickyStrip({
    super.key,
    required this.sticky,
    required this.onSticky,
  });

  final StickyModifiers sticky;
  final void Function(StickyModifierKey chip) onSticky;

  @override
  Widget build(BuildContext context) {
    final chips = [
      for (final chip in StickyModifiers.definitions)
        if (sticky.stateOf(chip.id) != StickyModifierState.off) chip,
    ];
    if (chips.isEmpty) return const SizedBox.shrink();
    return Container(
      key: const ValueKey('rs-sticky-strip'),
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
      decoration: BoxDecoration(
        color: const Color(0xE6161b26),
        borderRadius: BorderRadius.circular(16),
        border: Border.all(color: _kLine),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          for (final chip in chips)
            Padding(
              padding: const EdgeInsets.only(right: 4),
              child: InkWell(
                onTap: () => onSticky(chip),
                borderRadius: BorderRadius.circular(6),
                child: Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 8,
                    vertical: 3,
                  ),
                  decoration: BoxDecoration(
                    color: sticky.stateOf(chip.id) == StickyModifierState.locked
                        ? _kAccent
                        : const Color(0x332ba67a),
                    borderRadius: BorderRadius.circular(6),
                    border: Border.all(color: _kAccent),
                  ),
                  child: Text(
                    chip.label,
                    style: TextStyle(
                      fontSize: 12.5,
                      color:
                          sticky.stateOf(chip.id) == StickyModifierState.locked
                          ? const Color(0xFF10141c)
                          : _kText,
                    ),
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }
}
