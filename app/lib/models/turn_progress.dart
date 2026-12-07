/// Structured live execution progress pushed by the Rust gateway (`turn_progress`)
/// while a turn is running across any CLI lane.
class TurnProgressEntry {
  final String id;
  final String kind;
  final String category;
  final String toolName;
  final String title;
  final String detail;
  final String outcome;
  final String status;
  final int count;
  final int? durationMs;

  const TurnProgressEntry({
    required this.id,
    required this.kind,
    required this.category,
    required this.toolName,
    required this.title,
    required this.detail,
    required this.outcome,
    required this.status,
    required this.count,
    this.durationMs,
  });

  bool get isGroup => kind == 'group';
  bool get isRunning => status == 'running';
  bool get isFailed => status == 'failed';

  static TurnProgressEntry? fromJson(dynamic raw) {
    if (raw is! Map) return null;
    final title = (raw['title'] ?? raw['toolName'] ?? '').toString().trim();
    if (title.isEmpty) return null;
    return TurnProgressEntry(
      id: (raw['id'] ?? '').toString(),
      kind: (raw['kind'] ?? 'tool').toString(),
      category: (raw['category'] ?? 'delegate').toString(),
      toolName: (raw['toolName'] ?? '').toString(),
      title: title,
      detail: (raw['detail'] ?? '').toString().trim(),
      outcome: (raw['outcome'] ?? '').toString().trim(),
      status: (raw['status'] ?? 'done').toString(),
      count: (raw['count'] as num?)?.toInt() ?? 1,
      durationMs: (raw['durationMs'] as num?)?.toInt(),
    );
  }
}

class TurnProgress {
  final String phase;
  final String stageLabel;
  final int totalTools;
  final int completedTools;
  final int runningTools;
  final int failedTools;
  final String thought;
  final String activeSummary;
  final List<TurnProgressEntry> entries;

  const TurnProgress({
    required this.phase,
    required this.stageLabel,
    required this.totalTools,
    required this.completedTools,
    required this.runningTools,
    required this.failedTools,
    required this.thought,
    required this.activeSummary,
    required this.entries,
  });

  static TurnProgress? fromJson(dynamic raw) {
    if (raw is! Map) return null;
    final rawEntries = raw['entries'];
    final entries = <TurnProgressEntry>[];
    if (rawEntries is List) {
      for (final item in rawEntries) {
        final parsed = TurnProgressEntry.fromJson(item);
        if (parsed != null) entries.add(parsed);
      }
    }
    final thought = (raw['thought'] ?? '').toString().trim();
    final totalTools = (raw['totalTools'] as num?)?.toInt() ?? 0;
    if (entries.isEmpty && thought.isEmpty && totalTools <= 0) return null;
    return TurnProgress(
      phase: (raw['phase'] ?? 'running').toString(),
      stageLabel: (raw['stageLabel'] ?? '正在执行').toString(),
      totalTools: totalTools,
      completedTools: (raw['completedTools'] as num?)?.toInt() ?? 0,
      runningTools: (raw['runningTools'] as num?)?.toInt() ?? 0,
      failedTools: (raw['failedTools'] as num?)?.toInt() ?? 0,
      thought: thought,
      activeSummary: (raw['activeSummary'] ?? '').toString().trim(),
      entries: entries,
    );
  }
}
