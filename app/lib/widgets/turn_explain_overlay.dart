import 'package:flutter/material.dart';
import 'package:provider/provider.dart';

import '../providers/chat_provider.dart';
import '../services/chat_shell_view.dart' show shellMessageOwner;
import '../services/session_service.dart';
import '../services/settings_service.dart';

typedef TurnExplainFetcher = Future<Map<String, dynamic>> Function({
  required String sessionId,
  String? messageId,
  Map<String, dynamic>? progress,
});

/// Draggable, collapsible floating overlay that displays an Aux plain-language
/// translation ("说人话") of the active or historical turn's tool execution.
class TurnExplainOverlay {
  static OverlayEntry? _entry;
  static Offset? _savedOffset;

  static void dismiss() {
    _entry?.remove();
    _entry = null;
  }

  static void show(
    BuildContext context, {
    String? sessionId,
    String? messageId,
    Map<String, dynamic>? progress,
    TurnExplainFetcher? fetcher,
  }) {
    var resolvedSessionId = (sessionId != null && sessionId.trim().isNotEmpty)
        ? sessionId.trim()
        : (context.read<ChatProvider?>()?.executionSessionName ?? '');
    // Task-shell bubbles carry a composite `<sourceSessionId>:<messageId>` id
    // (see ChatShellView.record); split it so the backend can find the owner
    // session and the raw persisted message id.
    var resolvedMessageId = messageId?.trim();
    if (resolvedMessageId != null && resolvedMessageId.isNotEmpty) {
      final owner = shellMessageOwner(resolvedSessionId, resolvedMessageId);
      if (owner.sessionId.isNotEmpty) resolvedSessionId = owner.sessionId;
      resolvedMessageId = owner.messageId;
    }
    final overlay = Overlay.maybeOf(context);
    if (overlay == null) return;

    dismiss();
    final entry = OverlayEntry(
      builder: (_) => _TurnExplainFloatingPanel(
        sessionId: resolvedSessionId,
        messageId: resolvedMessageId,
        progress: progress,
        fetcher: fetcher,
        initialOffset: _savedOffset,
        onOffsetChanged: (offset) => _savedOffset = offset,
        onClose: dismiss,
      ),
    );
    _entry = entry;
    overlay.insert(entry);
  }
}

/// Compact pill button placed beside live turn progress or inside tool details.
class TurnExplainButton extends StatelessWidget {
  const TurnExplainButton({
    super.key,
    this.sessionId,
    this.messageId,
    this.progress,
    this.fetcher,
  });

  final String? sessionId;
  final String? messageId;

  /// On-screen progress snapshot sent as a fallback so 说人话 still works when
  /// the server cannot resolve the turn from its own trace.
  final Map<String, dynamic>? progress;
  final TurnExplainFetcher? fetcher;

  @override
  Widget build(BuildContext context) {
    return InkWell(
      key: const ValueKey('turn-explain-btn'),
      borderRadius: BorderRadius.circular(999),
      onTap: () => TurnExplainOverlay.show(
        context,
        sessionId: sessionId,
        messageId: messageId,
        progress: progress,
        fetcher: fetcher,
      ),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
        decoration: BoxDecoration(
          color: const Color(0x141267B5),
          border: Border.all(color: const Color(0x471267B5)),
          borderRadius: BorderRadius.circular(999),
        ),
        child: const Text(
          '说人话',
          style: TextStyle(
            fontSize: 11,
            fontWeight: FontWeight.w600,
            color: Color(0xFF1267b5),
          ),
        ),
      ),
    );
  }
}

class _TurnExplainFloatingPanel extends StatefulWidget {
  const _TurnExplainFloatingPanel({
    required this.sessionId,
    required this.onOffsetChanged,
    required this.onClose,
    this.messageId,
    this.progress,
    this.fetcher,
    this.initialOffset,
  });

  final String sessionId;
  final String? messageId;
  final Map<String, dynamic>? progress;
  final TurnExplainFetcher? fetcher;
  final Offset? initialOffset;
  final ValueChanged<Offset> onOffsetChanged;
  final VoidCallback onClose;

  @override
  State<_TurnExplainFloatingPanel> createState() =>
      _TurnExplainFloatingPanelState();
}

class _TurnExplainFloatingPanelState extends State<_TurnExplainFloatingPanel> {
  Offset? _offset;
  bool _collapsed = false;
  bool _loading = true;
  String? _error;
  Map<String, dynamic>? _data;

  @override
  void initState() {
    super.initState();
    _offset = widget.initialOffset;
    _fetch();
  }

  Future<void> _fetch() async {
    setState(() {
      _loading = true;
      _error = null;
    });
    if (widget.sessionId.isEmpty && widget.fetcher == null) {
      if (!mounted) return;
      setState(() {
        _loading = false;
        _error = '当前会话尚未就绪，暂时无法解读。';
      });
      return;
    }
    try {
      final result = widget.fetcher != null
          ? await widget.fetcher!(
              sessionId: widget.sessionId,
              messageId: widget.messageId,
              progress: widget.progress,
            )
          : await SessionService(
                settings: await SettingsService.getInstance(),
              ).explainProgress(
                widget.sessionId,
                messageId: widget.messageId,
                progress: widget.progress,
              );
      if (!mounted) return;
      setState(() {
        _loading = false;
        _data = result;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _loading = false;
        _error = '解读失败：$err';
      });
    }
  }

  Offset _clampedOffset(Offset raw, Size screen, double width) {
    final maxLeft = (screen.width - width - 8).clamp(8.0, screen.width);
    final maxTop = (screen.height - 56).clamp(8.0, screen.height);
    return Offset(
      raw.dx.clamp(8.0, maxLeft),
      raw.dy.clamp(8.0, maxTop),
    );
  }

  @override
  Widget build(BuildContext context) {
    final screen = MediaQuery.of(context).size;
    final width = (_collapsed ? 280.0 : 356.0).clamp(220.0, screen.width - 20);
    final pos = _clampedOffset(
      _offset ?? Offset(screen.width - width - 14, 72),
      screen,
      width,
    );
    final headline = (_data?['headline'] ?? '').toString().trim();
    final headerTitle = _loading && _data == null
        ? '正在翻译当前执行过程…'
        : (headline.isNotEmpty ? headline : '执行过程解读');

    return Positioned(
      left: pos.dx,
      top: pos.dy,
      width: width,
      child: Material(
        key: const ValueKey('turn-explain-pop'),
        elevation: 10,
        borderRadius: BorderRadius.circular(12),
        color: Colors.white,
        child: Container(
          decoration: BoxDecoration(
            border: Border.all(color: const Color(0xFFd0dce8)),
            borderRadius: BorderRadius.circular(12),
          ),
          clipBehavior: Clip.antiAlias,
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Container(
                padding: const EdgeInsets.symmetric(
                  horizontal: 10,
                  vertical: 7,
                ),
                decoration: BoxDecoration(
                  color: const Color(0xFFF3F8FD),
                  border: _collapsed
                      ? null
                      : const Border(
                          bottom: BorderSide(color: Color(0xFFe1e9f2)),
                        ),
                ),
                child: Row(
                  children: [
                    Expanded(
                      child: GestureDetector(
                        key: const ValueKey('turn-explain-drag-handle'),
                        behavior: HitTestBehavior.opaque,
                        onPanUpdate: (details) {
                          final next = _clampedOffset(
                            pos + details.delta,
                            screen,
                            width,
                          );
                          setState(() => _offset = next);
                          widget.onOffsetChanged(next);
                        },
                        onDoubleTap: () =>
                            setState(() => _collapsed = !_collapsed),
                        child: Row(
                          children: [
                            Container(
                              padding: const EdgeInsets.symmetric(
                                horizontal: 7,
                                vertical: 1.5,
                              ),
                              decoration: BoxDecoration(
                                color: const Color(0x241267B5),
                                borderRadius: BorderRadius.circular(999),
                              ),
                              child: const Text(
                                '说人话',
                                style: TextStyle(
                                  fontSize: 10.8,
                                  fontWeight: FontWeight.w700,
                                  color: Color(0xFF1267b5),
                                ),
                              ),
                            ),
                            const SizedBox(width: 7),
                            Expanded(
                              child: Text(
                                headerTitle,
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                                style: const TextStyle(
                                  fontSize: 12.2,
                                  fontWeight: FontWeight.w600,
                                  color: Color(0xFF1f2f42),
                                ),
                              ),
                            ),
                          ],
                        ),
                      ),
                    ),
                    _HeaderAction(
                      key: const ValueKey('turn-explain-refresh'),
                      icon: Icons.refresh_rounded,
                      tooltip: '重新解读最新进度',
                      onTap: _loading ? null : _fetch,
                    ),
                    _HeaderAction(
                      key: const ValueKey('turn-explain-collapse'),
                      icon: _collapsed
                          ? Icons.open_in_full_rounded
                          : Icons.remove_rounded,
                      tooltip: _collapsed ? '展开' : '收起',
                      onTap: () => setState(() => _collapsed = !_collapsed),
                    ),
                    _HeaderAction(
                      key: const ValueKey('turn-explain-close'),
                      icon: Icons.close_rounded,
                      tooltip: '关闭',
                      onTap: widget.onClose,
                    ),
                  ],
                ),
              ),
              if (!_collapsed)
                ConstrainedBox(
                  constraints: BoxConstraints(
                    maxHeight: (screen.height * 0.6).clamp(180.0, 420.0),
                  ),
                  child: SingleChildScrollView(
                    padding: const EdgeInsets.all(12),
                    child: _buildBody(),
                  ),
                ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _buildBody() {
    if (_loading && _data == null) {
      return const Row(
        children: [
          SizedBox(
            width: 14,
            height: 14,
            child: CircularProgressIndicator(
              strokeWidth: 2,
              color: Color(0xFF1267b5),
            ),
          ),
          SizedBox(width: 9),
          Expanded(
            child: Text(
              '正在结合最新步骤和验证结果，为你翻译成大白话…',
              style: TextStyle(fontSize: 12.2, color: Color(0xFF607287)),
            ),
          ),
        ],
      );
    }
    if (_error != null) {
      return Container(
        padding: const EdgeInsets.all(8),
        decoration: BoxDecoration(
          color: const Color(0x18B64E43),
          borderRadius: BorderRadius.circular(7),
        ),
        child: Text(
          _error!,
          style: const TextStyle(fontSize: 12.2, color: Color(0xFFb64e43)),
        ),
      );
    }
    final data = _data ?? const <String, dynamic>{};
    final fallback = data['fallback'] == true;
    final auxError = (data['auxError'] ?? '').toString().trim();
    final headline = (data['headline'] ?? '当前执行过程摘要').toString();
    final doing = (data['doing'] ?? '').toString().trim();
    final next = (data['next'] ?? '').toString().trim();
    final verified = (data['verified'] is List)
        ? (data['verified'] as List)
            .map((e) => e.toString().trim())
            .where((e) => e.isNotEmpty)
            .toList()
        : const <String>[];
    final isStreaming = data['isStreaming'] == true;
    final source = data['source'] == 'aux'
        ? (data['model'] != null ? 'Aux · ${data['model']}' : 'Aux 辅助解读')
        : '本地规则摘要';

    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        if (fallback && auxError.isNotEmpty)
          Container(
            margin: const EdgeInsets.only(bottom: 8),
            padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
            decoration: BoxDecoration(
              color: const Color(0x1AD9822B),
              borderRadius: BorderRadius.circular(7),
            ),
            child: Text(
              auxError,
              style: const TextStyle(fontSize: 11.2, color: Color(0xFF607287)),
            ),
          ),
        Text(
          headline,
          style: const TextStyle(
            fontSize: 13.8,
            fontWeight: FontWeight.w700,
            color: Color(0xFF1f2f42),
          ),
        ),
        if (doing.isNotEmpty) ...[
          const SizedBox(height: 8),
          Text(
            isStreaming ? '正在做什么 / 刚才做了什么' : '这轮做了什么',
            style: const TextStyle(
              fontSize: 11,
              fontWeight: FontWeight.w600,
              color: Color(0xFF607287),
            ),
          ),
          const SizedBox(height: 3),
          Text(
            doing,
            style: const TextStyle(
              fontSize: 12.5,
              height: 1.45,
              color: Color(0xFF1f2f42),
            ),
          ),
        ],
        if (verified.isNotEmpty) ...[
          const SizedBox(height: 8),
          const Text(
            '已验证与关键结果',
            style: TextStyle(
              fontSize: 11,
              fontWeight: FontWeight.w600,
              color: Color(0xFF607287),
            ),
          ),
          const SizedBox(height: 4),
          for (final item in verified)
            Padding(
              padding: const EdgeInsets.symmetric(vertical: 1.5),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Container(
                    width: 6,
                    height: 6,
                    margin: const EdgeInsets.only(top: 6, right: 6),
                    decoration: BoxDecoration(
                      shape: BoxShape.circle,
                      color: RegExp(r'失败|报错|异常|error|failed', caseSensitive: false)
                              .hasMatch(item)
                          ? const Color(0xFFb64e43)
                          : const Color(0xFF1e8a55),
                    ),
                  ),
                  Expanded(
                    child: Text(
                      item,
                      style: const TextStyle(
                        fontSize: 12.2,
                        height: 1.4,
                        color: Color(0xFF1f2f42),
                      ),
                    ),
                  ),
                ],
              ),
            ),
        ],
        if (next.isNotEmpty) ...[
          const SizedBox(height: 8),
          Text(
            isStreaming ? '接下来预计' : '结论',
            style: const TextStyle(
              fontSize: 11,
              fontWeight: FontWeight.w600,
              color: Color(0xFF607287),
            ),
          ),
          const SizedBox(height: 3),
          Text(
            next,
            style: const TextStyle(
              fontSize: 12.3,
              height: 1.45,
              color: Color(0xFF1f2f42),
            ),
          ),
        ],
        const SizedBox(height: 8),
        Text(
          source,
          style: const TextStyle(fontSize: 10.8, color: Color(0xFF7a8ca1)),
        ),
      ],
    );
  }
}

class _HeaderAction extends StatelessWidget {
  const _HeaderAction({
    super.key,
    required this.icon,
    required this.tooltip,
    required this.onTap,
  });

  final IconData icon;
  final String tooltip;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    return Tooltip(
      message: tooltip,
      child: InkWell(
        borderRadius: BorderRadius.circular(6),
        onTap: onTap,
        child: SizedBox(
          width: 24,
          height: 24,
          child: Icon(
            icon,
            size: 15,
            color: onTap == null
                ? const Color(0xFFb0becf)
                : const Color(0xFF607287),
          ),
        ),
      ),
    );
  }
}
