import 'package:flutter/material.dart';

/// Offers employee names while the user is typing an inline @ mention.
/// The message itself remains ordinary text and is interpreted by the server.
class ChatEmployeeMentions extends StatefulWidget {
  const ChatEmployeeMentions({
    super.key,
    required this.controller,
    required this.focusNode,
    required this.loadEmployees,
  });

  final TextEditingController controller;
  final FocusNode focusNode;
  final Future<List<Map<String, dynamic>>> Function() loadEmployees;

  @override
  State<ChatEmployeeMentions> createState() => _ChatEmployeeMentionsState();
}

class _ChatEmployeeMentionsState extends State<ChatEmployeeMentions> {
  List<Map<String, dynamic>>? _employees;
  bool _loading = false;
  bool _failed = false;
  int _generation = 0;

  RegExpMatch? get _mention {
    final value = widget.controller.value;
    final cursor = value.selection.baseOffset;
    if (!widget.focusNode.hasFocus ||
        !value.selection.isCollapsed ||
        cursor < 0 ||
        cursor > value.text.length) {
      return null;
    }
    // Match the server's word boundary: Chinese prose may directly precede @,
    // while an address being typed should not open employee suggestions.
    return RegExp(
      r'(?:^|[\s\u3400-\u9fff\u{20000}-\u{3134f},，、。:：;；!！?？()（）\[\]【】{}<>《》"“”‘’])@([^@\n\r]*)$',
      unicode: true,
    ).firstMatch(value.text.substring(0, cursor));
  }

  @override
  void initState() {
    super.initState();
    widget.controller.addListener(_changed);
    widget.focusNode.addListener(_changed);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _changed();
    });
  }

  @override
  void didUpdateWidget(ChatEmployeeMentions oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.controller != widget.controller) {
      oldWidget.controller.removeListener(_changed);
      widget.controller.addListener(_changed);
    }
    if (oldWidget.focusNode != widget.focusNode) {
      oldWidget.focusNode.removeListener(_changed);
      widget.focusNode.addListener(_changed);
    }
  }

  @override
  void dispose() {
    widget.controller.removeListener(_changed);
    widget.focusNode.removeListener(_changed);
    super.dispose();
  }

  void _changed() {
    if (!mounted) return;
    if (_mention == null) {
      _generation++;
      _employees = null;
      _loading = false;
      _failed = false;
    } else if (_employees == null && !_loading && !_failed) {
      _load();
    }
    setState(() {});
  }

  Future<void> _load() async {
    final generation = ++_generation;
    _loading = true;
    _failed = false;
    try {
      final employees = await widget.loadEmployees();
      if (!mounted || generation != _generation) return;
      setState(() {
        _employees = employees;
        _loading = false;
      });
    } catch (_) {
      if (!mounted || generation != _generation) return;
      setState(() {
        _loading = false;
        _failed = true;
      });
    }
  }

  void _insert(String name) {
    final match = _mention;
    if (match == null) return;
    final value = widget.controller.value;
    final cursor = value.selection.baseOffset;
    final start = cursor - match.group(1)!.length - 1;
    final inserted = '@$name ';
    widget.controller.value = TextEditingValue(
      text: value.text.replaceRange(start, cursor, inserted),
      selection: TextSelection.collapsed(offset: start + inserted.length),
    );
    widget.focusNode.requestFocus();
  }

  @override
  Widget build(BuildContext context) {
    final match = _mention;
    if (match == null) return const SizedBox.shrink();
    final query = match.group(1)!.toLowerCase();
    final all = _employees ?? const <Map<String, dynamic>>[];
    final matches = all.where((employee) {
      final name = '${employee['name'] ?? ''}'.trim();
      return name.isNotEmpty && name.toLowerCase().startsWith(query);
    }).toList();
    if (!_loading && !_failed && matches.isEmpty) {
      return const SizedBox.shrink();
    }
    // Share the TextField tap region so iOS / desktop `onTapOutside` handlers
    // do not unfocus the input on pointer-down and dismiss the list before
    // `ListTile.onTap` or the retry button fires.
    return TextFieldTapRegion(
      child: ExcludeFocus(
        child: Padding(
          padding: const EdgeInsets.only(bottom: 6),
          child: Material(
            elevation: 2,
            borderRadius: BorderRadius.circular(10),
            clipBehavior: Clip.antiAlias,
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxHeight: 180),
              child: _loading
                  ? const Padding(
                      padding: EdgeInsets.all(12),
                      child: Text('正在加载虚拟员工…'),
                    )
                  : _failed
                  ? TextButton(
                      onPressed: () {
                        setState(() {
                          _load();
                        });
                      },
                      child: const Text('员工列表加载失败，点击重试'),
                    )
                  : ListView.builder(
                      shrinkWrap: true,
                      itemCount: matches.length,
                      itemBuilder: (context, index) {
                        final employee = matches[index];
                        final name = '${employee['name']}'.trim();
                        final duplicate =
                            all
                                .where(
                                  (other) =>
                                      '${other['name'] ?? ''}'.trim() == name,
                                )
                                .length >
                            1;
                        return ListTile(
                          dense: true,
                          leading: Text('${employee['avatar'] ?? '👤'}'),
                          title: Text(name),
                          subtitle: duplicate
                              ? const Text('重名，请先修改员工名称')
                              : null,
                          enabled: !duplicate,
                          onTap: duplicate ? null : () => _insert(name),
                        );
                      },
                    ),
            ),
          ),
        ),
      ),
    );
  }
}
