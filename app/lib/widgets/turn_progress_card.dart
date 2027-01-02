import 'package:flutter/material.dart';
import '../models/turn_progress.dart';
import '../utils/format.dart';
import 'turn_explain_overlay.dart';

/// Live execution progress card shown inside an active assistant bubble while
/// any CLI is working through tools and reasoning steps. Collapses to a compact
/// single-row summary bar once settled so it doesn't take vertical space.
class TurnProgressCard extends StatefulWidget {
  const TurnProgressCard({
    super.key,
    required this.progress,
    this.settled = false,
    this.messageId,
    this.explainFetcher,
  });

  final TurnProgress progress;
  final bool settled;
  final String? messageId;
  final TurnExplainFetcher? explainFetcher;

  @override
  State<TurnProgressCard> createState() => _TurnProgressCardState();
}

class _TurnProgressCardState extends State<TurnProgressCard> {
  late bool _expanded = !widget.settled;

  @override
  void didUpdateWidget(covariant TurnProgressCard oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.settled != widget.settled) {
      _expanded = !widget.settled;
    }
  }

  Color _dotColor() {
    if (widget.progress.failedTools > 0) return const Color(0xFFb64e43);
    if (widget.settled || widget.progress.phase == 'output') {
      return const Color(0xFF1e8a55);
    }
    return const Color(0xFF1267b5);
  }

  String _metaText() {
    final parts = <String>[];
    if (widget.progress.totalTools > 0) {
      parts.add(
        widget.settled
            ? '共 ${widget.progress.totalTools} 步'
            : '第 ${widget.progress.totalTools} 步',
      );
    }
    if (widget.progress.failedTools > 0) {
      parts.add('${widget.progress.failedTools} 项异常');
    }
    return parts.join(' · ');
  }

  @override
  Widget build(BuildContext context) {
    final progress = widget.progress;
    final settled = widget.settled;
    final headerText = settled
        ? (progress.failedTools > 0 ? '执行已结束（含异常步骤）' : '执行过程摘要')
        : progress.stageLabel;
    final meta = _metaText();
    final hasBody = progress.thought.isNotEmpty || progress.entries.isNotEmpty;
    final showBody = hasBody && (!settled || _expanded);

    final headerRow = Row(
      children: [
        Container(
          width: 7,
          height: 7,
          margin: const EdgeInsets.only(right: 7),
          decoration: BoxDecoration(
            color: _dotColor(),
            shape: BoxShape.circle,
          ),
        ),
        Expanded(
          child: Text(
            headerText,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: const TextStyle(
              fontSize: 12.5,
              fontWeight: FontWeight.w600,
              color: Color(0xFF20364d),
            ),
          ),
        ),
        if (meta.isNotEmpty)
          Padding(
            padding: const EdgeInsets.only(left: 8),
            child: Text(
              meta,
              style: TextStyle(
                fontSize: 11.5,
                color: progress.failedTools > 0
                    ? const Color(0xFFb64e43)
                    : const Color(0xFF6f8096),
              ),
            ),
          ),
        const SizedBox(width: 6),
        TurnExplainButton(
          messageId: widget.messageId,
          progress: progress.toJson(isStreaming: !settled),
          fetcher: widget.explainFetcher,
        ),
        if (settled && hasBody) ...[
          const SizedBox(width: 2),
          Icon(
            _expanded ? Icons.expand_less : Icons.expand_more,
            size: 16,
            color: const Color(0xFF6f8096),
          ),
        ],
      ],
    );

    return Container(
      key: const ValueKey('live-turn-progress-card'),
      margin: const EdgeInsets.only(top: 6),
      padding: EdgeInsets.symmetric(
        horizontal: 10,
        vertical: settled && !_expanded ? 6 : 8,
      ),
      decoration: BoxDecoration(
        color: const Color(0xFFf8fbff),
        border: Border.all(color: const Color(0xFFdce6f1)),
        borderRadius: BorderRadius.circular(9),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          if (settled && hasBody)
            GestureDetector(
              behavior: HitTestBehavior.opaque,
              onTap: () => setState(() => _expanded = !_expanded),
              child: headerRow,
            )
          else
            headerRow,
          if (showBody && progress.thought.isNotEmpty)
            Container(
              margin: const EdgeInsets.only(top: 6),
              padding: const EdgeInsets.only(left: 8, top: 2, bottom: 2),
              decoration: const BoxDecoration(
                border: Border(
                  left: BorderSide(color: Color(0xFFc8d7e8), width: 2),
                ),
              ),
              child: Text(
                progress.thought,
                maxLines: 2,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(
                  fontSize: 12,
                  height: 1.4,
                  color: Color(0xFF6f8096),
                ),
              ),
            ),
          if (showBody && progress.entries.isNotEmpty) ...[
            const SizedBox(height: 6),
            ConstrainedBox(
              constraints: const BoxConstraints(maxHeight: 200),
              child: SingleChildScrollView(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    for (final entry in progress.entries) _EntryRow(entry: entry),
                  ],
                ),
              ),
            ),
          ],
        ],
      ),
    );
  }
}

class _EntryRow extends StatelessWidget {
  const _EntryRow({required this.entry});
  final TurnProgressEntry entry;

  @override
  Widget build(BuildContext context) {
    final iconText = switch (entry.status) {
      'running' => '▶',
      'failed' => '✕',
      _ => '✓',
    };
    final iconColor = switch (entry.status) {
      'running' => const Color(0xFF1267b5),
      'failed' => const Color(0xFFb64e43),
      _ => const Color(0xFF1e8a55),
    };
    final bgColor = entry.isRunning
        ? const Color(0x141267B5)
        : entry.isFailed
        ? const Color(0x14B64E43)
        : Colors.transparent;
    final durText =
        entry.durationMs != null ? formatDuration(entry.durationMs) : '';

    return Container(
      margin: const EdgeInsets.symmetric(vertical: 1.5),
      padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 2),
      decoration: BoxDecoration(
        color: bgColor,
        borderRadius: BorderRadius.circular(5),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          SizedBox(
            width: 15,
            child: Text(
              iconText,
              textAlign: TextAlign.center,
              style: TextStyle(fontSize: 11, color: iconColor),
            ),
          ),
          const SizedBox(width: 4),
          Expanded(
            child: Wrap(
              spacing: 6,
              runSpacing: 2,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: [
                Text(
                  entry.title,
                  style: TextStyle(
                    fontSize: 12.2,
                    height: 1.35,
                    fontWeight:
                        entry.isRunning ? FontWeight.w600 : FontWeight.normal,
                    color: entry.isGroup
                        ? const Color(0xFF6f8096)
                        : const Color(0xFF20364d),
                  ),
                ),
                if (entry.detail.isNotEmpty)
                  Text(
                    entry.detail,
                    style: const TextStyle(
                      fontSize: 11.2,
                      color: Color(0xFF6f8096),
                    ),
                  ),
                if (entry.outcome.isNotEmpty)
                  Container(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 6,
                      vertical: 0.5,
                    ),
                    decoration: BoxDecoration(
                      color: entry.isFailed
                          ? const Color(0x22B64E43)
                          : (entry.category == 'verify' ||
                                entry.category == 'git') &&
                                !entry.isRunning
                          ? const Color(0x1F1E8A55)
                          : const Color(0x1F6F8096),
                      borderRadius: BorderRadius.circular(999),
                    ),
                    child: Text(
                      entry.outcome,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: 11,
                        color: entry.isFailed
                            ? const Color(0xFFb64e43)
                            : (entry.category == 'verify' ||
                                  entry.category == 'git') &&
                                  !entry.isRunning
                            ? const Color(0xFF1e8a55)
                            : const Color(0xFF56677d),
                      ),
                    ),
                  ),
              ],
            ),
          ),
          if (durText.isNotEmpty)
            Padding(
              padding: const EdgeInsets.only(left: 6),
              child: Text(
                durText,
                style: const TextStyle(
                  fontSize: 10.8,
                  color: Color(0xFF6f8096),
                ),
              ),
            ),
        ],
      ),
    );
  }
}
