import 'package:flutter/material.dart';

import '../i18n.dart';
import '../models/message.dart';
import '../services/connection_diagnostic_service.dart';
import '../theme.dart';
import 'connection_diagnostic_banner.dart';
import 'message_bubble.dart';
import 'thinking_indicator.dart';

/// Used both before session resolution (opening or creating a task) and while
/// the first history page loads.
///
/// When [initialUserText] is provided (newly created task), renders a full
/// chat-session shell right away — header, optimistic user bubble, and live
/// thinking/status indicator — so the user enters the conversation immediately
/// instead of waiting on a frozen creation form.
class ChatLoadingView extends StatelessWidget {
  const ChatLoadingView({
    super.key,
    this.title,
    this.dirName = '',
    this.initialUserText,
    this.error,
    this.status,
    this.capacityExceeded = false,
    required this.onRetry,
    this.onClose,
    this.onOpenCapacityCleanup,
    this.onEditDraft,
    this.diagnosticReport,
    this.diagnosing = false,
    this.onRerunDiagnostic,
  });

  final String? title;
  final String dirName;
  final String? initialUserText;
  final String? error;
  final String? status;
  final bool capacityExceeded;
  final VoidCallback onRetry;
  final VoidCallback? onClose;
  final VoidCallback? onOpenCapacityCleanup;
  final VoidCallback? onEditDraft;
  final ConnectionDiagnosticReport? diagnosticReport;
  final bool diagnosing;
  final Future<ConnectionDiagnosticReport?> Function()? onRerunDiagnostic;

  String get _headerLabel {
    final tTitle = title ?? '';
    return dirName.isNotEmpty && tTitle.isNotEmpty
        ? '$dirName / $tTitle'
        : tTitle;
  }

  @override
  Widget build(BuildContext context) {
    if (title != null && initialUserText != null && initialUserText!.isNotEmpty) {
      return _buildOptimisticSessionShell(context);
    }

    final content = Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.all(24),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            if (error == null) const CircularProgressIndicator(),
            const SizedBox(height: 16),
            Text(
              t(
                error != null
                    ? 'chatOpenFailed'
                    : title != null
                    ? 'chatOpeningTask'
                    : 'chatLoadingHistory',
              ),
              textAlign: TextAlign.center,
            ),
            if (status != null && status!.isNotEmpty)
              Padding(
                padding: const EdgeInsets.only(top: 6),
                child: Text(
                  status!,
                  textAlign: TextAlign.center,
                  style: const TextStyle(color: AppColors.muted, fontSize: 12.5),
                ),
              ),
            if (error != null) ...[
              const SizedBox(height: 8),
              Text(
                error!,
                textAlign: TextAlign.center,
                style: Theme.of(context).textTheme.bodySmall,
              ),
            ],
            if (diagnosing || diagnosticReport != null) ...[
              const SizedBox(height: 14),
              ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 420),
                child: ConnectionDiagnosticCard(
                  compact: true,
                  report: diagnosticReport,
                  running: diagnosing,
                  onRerun: onRerunDiagnostic,
                ),
              ),
            ],
            const SizedBox(height: 16),
            Wrap(
              spacing: 8,
              runSpacing: 8,
              alignment: WrapAlignment.center,
              children: [
                TextButton(onPressed: onRetry, child: Text(t('retry'))),
                if (error != null && onEditDraft != null)
                  TextButton(
                    onPressed: onEditDraft,
                    child: Text(t('chatEditDraft')),
                  ),
                if (error != null &&
                    capacityExceeded &&
                    onOpenCapacityCleanup != null)
                  TextButton(
                    onPressed: onOpenCapacityCleanup,
                    child: Text(t('chatViewCapacityCleanup')),
                  ),
              ],
            ),
          ],
        ),
      ),
    );
    if (title == null) return content;
    return Scaffold(
      key: const ValueKey('pending-chat-open'),
      backgroundColor: const Color(0xFFf4f8fd),
      appBar: AppBar(
        backgroundColor: const Color(0xFFffffff),
        surfaceTintColor: Colors.transparent,
        title: Text(_headerLabel),
        leading: BackButton(onPressed: onClose),
      ),
      body: content,
    );
  }

  Widget _buildOptimisticSessionShell(BuildContext context) {
    final userMsg = ChatMessage(
      role: MessageRole.user,
      content: initialUserText!,
    );
    final isFailed = error != null;
    final dotColor = isFailed ? AppColors.danger : const Color(0xFFa85a25);

    return Scaffold(
      key: const ValueKey('pending-chat-open'),
      backgroundColor: const Color(0xFFf4f8fd),
      body: Column(
        children: [
          Container(
            decoration: const BoxDecoration(
              color: Color(0xFFffffff),
              border: Border(bottom: BorderSide(color: Color(0xFFdce6f1))),
            ),
            child: SafeArea(
              bottom: false,
              child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 4),
                child: Row(
                  children: [
                    BackButton(onPressed: onClose),
                    Expanded(
                      child: Text(
                        _headerLabel,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(
                          color: Color(0xFF20364d),
                          fontSize: 15,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                    ),
                    Padding(
                      padding: const EdgeInsets.symmetric(horizontal: 12),
                      child: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          Container(
                            width: 8,
                            height: 8,
                            decoration: BoxDecoration(
                              color: dotColor,
                              shape: BoxShape.circle,
                            ),
                          ),
                          if (!isFailed) ...[
                            const SizedBox(width: 8),
                            const SizedBox(
                              width: 14,
                              height: 14,
                              child: CircularProgressIndicator(strokeWidth: 1.8),
                            ),
                          ],
                        ],
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ),
          Expanded(
            child: LayoutBuilder(
              builder: (context, constraints) {
                final width = constraints.maxWidth;
                final desktop = width >= 760;
                final laneWidth = desktop ? width.clamp(0.0, 980.0) : width;
                final sidePadding =
                    ((width - laneWidth) / 2) + (desktop ? 16.0 : 12.0);
                return ListView(
                  padding: EdgeInsets.fromLTRB(
                    sidePadding,
                    14,
                    sidePadding,
                    20,
                  ),
                  children: [
                    MessageBubble(
                      message: userMsg,
                      enableServerActions: false,
                    ),
                    const SizedBox(height: 8),
                    if (!isFailed)
                      ThinkingIndicator(
                        key: const ValueKey('pending-chat-thinking'),
                        label: status?.isNotEmpty == true
                            ? status!
                            : t('chatCreatingTask'),
                      )
                    else
                      _buildErrorCard(context),
                  ],
                );
              },
            ),
          ),
          if (!isFailed)
            Container(
              decoration: const BoxDecoration(
                color: Color(0xFFffffff),
                border: Border(top: BorderSide(color: Color(0xFFdce6f1))),
              ),
              child: SafeArea(
                top: false,
                child: Padding(
                  padding: const EdgeInsets.fromLTRB(12, 8, 12, 10),
                  child: Container(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 14,
                      vertical: 11,
                    ),
                    decoration: BoxDecoration(
                      color: const Color(0xFFf4f8fd),
                      borderRadius: BorderRadius.circular(20),
                      border: Border.all(color: const Color(0xFFdce6f1)),
                    ),
                    child: Row(
                      children: [
                        Expanded(
                          child: Text(
                            t('chatCreatingPlaceholder'),
                            style: const TextStyle(
                              color: AppColors.faint,
                              fontSize: 13.5,
                            ),
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }

  Widget _buildErrorCard(BuildContext context) {
    return Container(
      key: const ValueKey('pending-chat-error'),
      margin: const EdgeInsets.symmetric(vertical: 4),
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(
        color: AppColors.dangerSoft,
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: AppColors.danger.withValues(alpha: 0.35)),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              const Icon(
                Icons.error_outline_rounded,
                size: 18,
                color: AppColors.danger,
              ),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  t('chatCreateFailed'),
                  style: const TextStyle(
                    color: AppColors.danger,
                    fontSize: 13.5,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
            ],
          ),
          const SizedBox(height: 6),
          Text(
            error!,
            style: const TextStyle(color: AppColors.text, fontSize: 12.5),
          ),
          const SizedBox(height: 10),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: [
              FilledButton(
                key: const ValueKey('pending-chat-retry'),
                onPressed: onRetry,
                style: FilledButton.styleFrom(
                  backgroundColor: AppColors.accentDark,
                  visualDensity: VisualDensity.compact,
                ),
                child: Text(t('retry')),
              ),
              if (onEditDraft != null)
                OutlinedButton(
                  key: const ValueKey('pending-chat-edit-draft'),
                  onPressed: onEditDraft,
                  style: OutlinedButton.styleFrom(
                    visualDensity: VisualDensity.compact,
                  ),
                  child: Text(t('chatEditDraft')),
                ),
              if (capacityExceeded && onOpenCapacityCleanup != null)
                TextButton(
                  key: const ValueKey('pending-chat-capacity-cleanup'),
                  onPressed: onOpenCapacityCleanup,
                  child: Text(t('chatViewCapacityCleanup')),
                ),
            ],
          ),
        ],
      ),
    );
  }
}
