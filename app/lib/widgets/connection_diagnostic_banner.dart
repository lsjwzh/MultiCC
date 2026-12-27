import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../i18n.dart';
import '../services/connection_diagnostic_service.dart';
import '../theme.dart';

IconData _issueIcon(DiagnosticIssueKind issue) => switch (issue) {
  DiagnosticIssueKind.healthy => Icons.check_circle_outline_rounded,
  DiagnosticIssueKind.deviceOffline => Icons.wifi_off_rounded,
  DiagnosticIssueKind.dnsSystemFailure ||
  DiagnosticIssueKind.dnsNotFound ||
  DiagnosticIssueKind.dnsProxyFakeIp => Icons.dns_rounded,
  DiagnosticIssueKind.ipv6RoutingIssue => Icons.alt_route_rounded,
  DiagnosticIssueKind.tlsCertificateMismatch ||
  DiagnosticIssueKind.tlsHandshakeFailed ||
  DiagnosticIssueKind.insecureAddress => Icons.gpp_maybe_outlined,
  DiagnosticIssueKind.authFailed => Icons.key_off_outlined,
  DiagnosticIssueKind.captivePortal => Icons.public_off_rounded,
  DiagnosticIssueKind.serverBooting => Icons.hourglass_top_rounded,
  DiagnosticIssueKind.upstreamGatewayError ||
  DiagnosticIssueKind.tcpRefused ||
  DiagnosticIssueKind.tcpTimeout => Icons.cloud_off_rounded,
  DiagnosticIssueKind.invalidAddress ||
  DiagnosticIssueKind.notMulticc ||
  DiagnosticIssueKind.incompatible ||
  DiagnosticIssueKind.unknown => Icons.error_outline_rounded,
};

Color _issueAccentColor(DiagnosticIssueKind issue) => switch (issue) {
  DiagnosticIssueKind.healthy => AppColors.success,
  DiagnosticIssueKind.serverBooting ||
  DiagnosticIssueKind.ipv6RoutingIssue => AppColors.warning,
  _ => AppColors.danger,
};

Color _issueSurfaceColor(DiagnosticIssueKind issue) => switch (issue) {
  DiagnosticIssueKind.healthy => const Color(0xFFecf9f3),
  DiagnosticIssueKind.serverBooting ||
  DiagnosticIssueKind.ipv6RoutingIssue => const Color(0xFFfff7ed),
  _ => AppColors.dangerSoft,
};

Color _stepColor(DiagnosticStepStatus status) => switch (status) {
  DiagnosticStepStatus.passed => AppColors.success,
  DiagnosticStepStatus.warning => AppColors.warning,
  DiagnosticStepStatus.failed => AppColors.danger,
  DiagnosticStepStatus.skipped => AppColors.faint,
};

IconData _stepIcon(DiagnosticStepStatus status) => switch (status) {
  DiagnosticStepStatus.passed => Icons.check_circle_rounded,
  DiagnosticStepStatus.warning => Icons.warning_amber_rounded,
  DiagnosticStepStatus.failed => Icons.cancel_rounded,
  DiagnosticStepStatus.skipped => Icons.remove_circle_outline_rounded,
};

/// Inline diagnostic summary card / banner shown when connection fails or when
/// the user explicitly runs connection diagnostics.
class ConnectionDiagnosticCard extends StatelessWidget {
  const ConnectionDiagnosticCard({
    super.key,
    required this.report,
    this.running = false,
    this.compact = false,
    this.onRetry,
    this.onRerun,
  });

  final ConnectionDiagnosticReport? report;
  final bool running;
  final bool compact;
  final VoidCallback? onRetry;
  final Future<ConnectionDiagnosticReport?> Function()? onRerun;

  @override
  Widget build(BuildContext context) {
    if (!running && report == null) return const SizedBox.shrink();

    if (report == null) {
      return Container(
        key: const ValueKey('connection-diagnostic-running'),
        padding: EdgeInsets.symmetric(
          horizontal: compact ? 12 : 12,
          vertical: compact ? 8 : 10,
        ),
        decoration: BoxDecoration(
          color: AppColors.blueSoft,
          border: Border.all(color: AppColors.line),
          borderRadius: BorderRadius.circular(compact ? 8 : 10),
        ),
        child: Row(
          children: [
            const SizedBox(
              width: 14,
              height: 14,
              child: CircularProgressIndicator(
                strokeWidth: 2,
                color: AppColors.accent,
              ),
            ),
            const SizedBox(width: 10),
            Expanded(
              child: Text(
                t('connDiagRunning'),
                style: const TextStyle(
                  color: AppColors.text,
                  fontSize: 12.5,
                  fontWeight: FontWeight.w500,
                ),
              ),
            ),
          ],
        ),
      );
    }

    final current = report!;
    final accent = _issueAccentColor(current.issue);
    final bg = _issueSurfaceColor(current.issue);

    return Semantics(
      liveRegion: true,
      child: Container(
        key: const ValueKey('connection-diagnostic-card'),
        padding: EdgeInsets.all(compact ? 10 : 12),
        decoration: BoxDecoration(
          color: bg,
          border: Border.all(color: accent.withValues(alpha: 0.35)),
          borderRadius: BorderRadius.circular(compact ? 8 : 10),
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: MainAxisSize.min,
          children: [
            Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Padding(
                  padding: const EdgeInsets.only(top: 1),
                  child: Icon(_issueIcon(current.issue), color: accent, size: 17),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    current.headline,
                    style: TextStyle(
                      color: accent,
                      fontSize: compact ? 12.5 : 13,
                      fontWeight: FontWeight.w600,
                      height: 1.3,
                    ),
                  ),
                ),
                if (running) ...[
                  const SizedBox(width: 8),
                  SizedBox(
                    width: 13,
                    height: 13,
                    child: CircularProgressIndicator(
                      strokeWidth: 2,
                      color: accent,
                    ),
                  ),
                ],
              ],
            ),
            const SizedBox(height: 4),
            Padding(
              padding: const EdgeInsets.only(left: 25),
              child: Text(
                current.suggestion,
                style: const TextStyle(
                  color: AppColors.text,
                  fontSize: 12,
                  height: 1.4,
                ),
              ),
            ),
            const SizedBox(height: 6),
            Padding(
              padding: const EdgeInsets.only(left: 17),
              child: Wrap(
                spacing: 6,
                runSpacing: 4,
                children: [
                  TextButton.icon(
                    key: const ValueKey('connection-diagnostic-details-btn'),
                    style: TextButton.styleFrom(
                      foregroundColor: AppColors.accentDark,
                      visualDensity: VisualDensity.compact,
                      padding: const EdgeInsets.symmetric(
                        horizontal: 8,
                        vertical: 4,
                      ),
                      textStyle: const TextStyle(
                        fontSize: 12,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                    onPressed: () => showConnectionDiagnosticSheet(
                      context,
                      report: current,
                      onRerun: onRerun,
                    ),
                    icon: const Icon(Icons.troubleshoot_rounded, size: 15),
                    label: Text(t('connDiagViewDetails')),
                  ),
                  if (onRetry != null)
                    TextButton.icon(
                      key: const ValueKey('connection-diagnostic-retry-btn'),
                      style: TextButton.styleFrom(
                        foregroundColor: AppColors.text,
                        visualDensity: VisualDensity.compact,
                        padding: const EdgeInsets.symmetric(
                          horizontal: 8,
                          vertical: 4,
                        ),
                        textStyle: const TextStyle(
                          fontSize: 12,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                      onPressed: onRetry,
                      icon: const Icon(Icons.refresh_rounded, size: 15),
                      label: Text(t('retry')),
                    ),
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// Opens a modal bottom sheet displaying the full layered diagnostic breakdown
/// with copyable report text and an optional re-run action.
Future<void> showConnectionDiagnosticSheet(
  BuildContext context, {
  required ConnectionDiagnosticReport report,
  Future<ConnectionDiagnosticReport?> Function()? onRerun,
}) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    backgroundColor: AppColors.panel,
    shape: const RoundedRectangleBorder(
      borderRadius: BorderRadius.vertical(
        top: Radius.circular(AppColors.radiusPanel),
      ),
    ),
    builder: (sheetCtx) => _ConnectionDiagnosticSheet(
      initialReport: report,
      onRerun: onRerun,
    ),
  );
}

class _ConnectionDiagnosticSheet extends StatefulWidget {
  const _ConnectionDiagnosticSheet({
    required this.initialReport,
    this.onRerun,
  });

  final ConnectionDiagnosticReport initialReport;
  final Future<ConnectionDiagnosticReport?> Function()? onRerun;

  @override
  State<_ConnectionDiagnosticSheet> createState() =>
      _ConnectionDiagnosticSheetState();
}

class _ConnectionDiagnosticSheetState
    extends State<_ConnectionDiagnosticSheet> {
  late ConnectionDiagnosticReport _report = widget.initialReport;
  bool _rerunning = false;
  bool _copied = false;

  Future<void> _rerun() async {
    final rerun = widget.onRerun;
    if (rerun == null || _rerunning) return;
    setState(() => _rerunning = true);
    try {
      final next = await rerun();
      if (mounted && next != null) {
        setState(() => _report = next);
      }
    } finally {
      if (mounted) setState(() => _rerunning = false);
    }
  }

  Future<void> _copy() async {
    await Clipboard.setData(ClipboardData(text: _report.toCopyableText()));
    if (!mounted) return;
    setState(() => _copied = true);
    await Future<void>.delayed(const Duration(seconds: 2));
    if (mounted) setState(() => _copied = false);
  }

  @override
  Widget build(BuildContext context) {
    final accent = _issueAccentColor(_report.issue);
    final bg = _issueSurfaceColor(_report.issue);
    final maxHeight = MediaQuery.of(context).size.height * 0.82;

    return SafeArea(
      top: false,
      child: ConstrainedBox(
        constraints: BoxConstraints(maxHeight: maxHeight),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            // Header
            Padding(
              padding: const EdgeInsets.fromLTRB(18, 14, 10, 10),
              child: Row(
                children: [
                  const Icon(
                    Icons.troubleshoot_rounded,
                    color: AppColors.accent,
                    size: 20,
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      t('connDiagTitle'),
                      style: const TextStyle(
                        color: AppColors.textBright,
                        fontSize: 16,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                  ),
                  IconButton(
                    icon: const Icon(Icons.close_rounded, size: 20),
                    color: AppColors.muted,
                    onPressed: () => Navigator.of(context).pop(),
                  ),
                ],
              ),
            ),
            const Divider(height: 1, color: AppColors.line),
            Flexible(
              child: SingleChildScrollView(
                padding: const EdgeInsets.fromLTRB(18, 14, 18, 14),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    // Target host readout
                    Container(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 10,
                        vertical: 8,
                      ),
                      decoration: BoxDecoration(
                        color: AppColors.bgSoft,
                        border: Border.all(color: AppColors.line),
                        borderRadius: BorderRadius.circular(8),
                      ),
                      child: Row(
                        children: [
                          Text(
                            '${t('connDiagTarget')}: ',
                            style: const TextStyle(
                              color: AppColors.muted,
                              fontSize: 12,
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                          Expanded(
                            child: Text(
                              _report.targetHost,
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: const TextStyle(
                                color: AppColors.text,
                                fontSize: 12,
                                fontFamily: 'monospace',
                              ),
                            ),
                          ),
                        ],
                      ),
                    ),
                    const SizedBox(height: 12),

                    // Summary box
                    Container(
                      padding: const EdgeInsets.all(12),
                      decoration: BoxDecoration(
                        color: bg,
                        border: Border.all(
                          color: accent.withValues(alpha: 0.35),
                        ),
                        borderRadius: BorderRadius.circular(10),
                      ),
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Row(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              Icon(
                                _issueIcon(_report.issue),
                                color: accent,
                                size: 18,
                              ),
                              const SizedBox(width: 8),
                              Expanded(
                                child: Text(
                                  _report.headline,
                                  style: TextStyle(
                                    color: accent,
                                    fontSize: 13.5,
                                    fontWeight: FontWeight.w700,
                                  ),
                                ),
                              ),
                            ],
                          ),
                          const SizedBox(height: 6),
                          Text(
                            _report.suggestion,
                            style: const TextStyle(
                              color: AppColors.text,
                              fontSize: 12.5,
                              height: 1.45,
                            ),
                          ),
                        ],
                      ),
                    ),
                    const SizedBox(height: 14),

                    // Layered step list
                    for (final step in _report.steps) ...[
                      _DiagnosticStepRow(step: step),
                      const SizedBox(height: 8),
                    ],
                  ],
                ),
              ),
            ),
            const Divider(height: 1, color: AppColors.line),
            Padding(
              padding: const EdgeInsets.fromLTRB(18, 10, 18, 12),
              child: Row(
                children: [
                  Expanded(
                    child: OutlinedButton.icon(
                      key: const ValueKey('connection-diagnostic-copy-btn'),
                      onPressed: _copy,
                      icon: Icon(
                        _copied ? Icons.check_rounded : Icons.copy_rounded,
                        size: 16,
                      ),
                      label: Text(
                        _copied ? t('connDiagCopied') : t('connDiagCopyReport'),
                      ),
                    ),
                  ),
                  if (widget.onRerun != null) ...[
                    const SizedBox(width: 10),
                    Expanded(
                      child: FilledButton.icon(
                        key: const ValueKey('connection-diagnostic-rerun-btn'),
                        onPressed: _rerunning ? null : _rerun,
                        icon: _rerunning
                            ? const SizedBox(
                                width: 14,
                                height: 14,
                                child: CircularProgressIndicator(
                                  strokeWidth: 2,
                                  color: AppColors.onAccent,
                                ),
                              )
                            : const Icon(Icons.refresh_rounded, size: 16),
                        label: Text(t('connDiagRerun')),
                      ),
                    ),
                  ],
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _DiagnosticStepRow extends StatelessWidget {
  const _DiagnosticStepRow({required this.step});

  final DiagnosticStep step;

  @override
  Widget build(BuildContext context) {
    final color = _stepColor(step.status);
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 11, vertical: 9),
      decoration: BoxDecoration(
        color: AppColors.well,
        border: Border.all(color: AppColors.line),
        borderRadius: BorderRadius.circular(8),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Padding(
            padding: const EdgeInsets.only(top: 1),
            child: Icon(_stepIcon(step.status), color: color, size: 17),
          ),
          const SizedBox(width: 9),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Row(
                  children: [
                    Text(
                      step.label,
                      style: const TextStyle(
                        color: AppColors.textBright,
                        fontSize: 13,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                    const SizedBox(width: 6),
                    Container(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 6,
                        vertical: 1.5,
                      ),
                      decoration: BoxDecoration(
                        color: color.withValues(alpha: 0.12),
                        borderRadius: BorderRadius.circular(99),
                      ),
                      child: Text(
                        step.statusLabel,
                        style: TextStyle(
                          color: color,
                          fontSize: 10.5,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                    ),
                    const Spacer(),
                    if (step.latencyMs != null)
                      Text(
                        '${step.latencyMs}ms',
                        style: const TextStyle(
                          color: AppColors.muted,
                          fontSize: 11,
                          fontFamily: 'monospace',
                        ),
                      ),
                  ],
                ),
                if (step.detail.isNotEmpty) ...[
                  const SizedBox(height: 3),
                  Text(
                    step.detail,
                    style: const TextStyle(
                      color: AppColors.muted,
                      fontSize: 11.5,
                      height: 1.35,
                    ),
                  ),
                ],
              ],
            ),
          ),
        ],
      ),
    );
  }
}
