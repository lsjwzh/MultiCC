import '../services/air_service.dart';

class AirTaskGroup {
  const AirTaskGroup(this.id, this.name, this.ids);

  final String id;
  final String name;
  final List<String> ids;

  factory AirTaskGroup.fromJson(Map<String, dynamic> row) => AirTaskGroup(
    row['id'] as String,
    row['name'] as String,
    List<String>.from(row['ids'] as List),
  );

  Map<String, dynamic> toJson() => {'id': id, 'name': name, 'ids': ids};

  static List<AirTaskGroup> move(
    List<AirTaskGroup> folders,
    String taskId,
    String? target,
  ) => [
    for (final folder in folders)
      AirTaskGroup(folder.id, folder.name, [
        if (folder.id == target) taskId,
        for (final id in folder.ids)
          if (id != taskId) id,
      ]),
  ];

  /// 与 Web 一致。手动归组优先，其次是随标题推送的主题，最后才用历史索引。
  static List<AirTaskGroup> topics({
    required List<AirTaskGroup> folders,
    required Iterable<AirTask> live,
    required Map<String, dynamic> cached,
    required String unassigned,
    Set<String> deleted = const {},
  }) {
    final seen = folders.expand((f) => f.ids).toSet()..addAll(deleted);
    final topics = <String, AirTaskGroup>{};
    void add(String name, String taskId) {
      if (!seen.add(taskId)) return;
      final key = 'topic:${name.toLowerCase()}';
      final group = topics.putIfAbsent(
        key,
        () => AirTaskGroup(key, name.isEmpty ? unassigned : name, []),
      );
      group.ids.add(taskId);
    }

    final overrideInline = cached['overrideInline'] == true;
    for (final task in live) {
      if (task.status == 'archived') {
        seen.add(task.id);
      } else if (!overrideInline) {
        final name = task.aiTopic?.trim() ?? '';
        if (name.isNotEmpty) add(name, task.id);
      }
    }
    for (final group in cached['groups'] ?? const []) {
      for (final id in group['ids']) {
        add(group['name'], id);
      }
    }
    for (final id in cached['ungrouped'] ?? const []) {
      add('', id);
    }
    return topics.values.toList();
  }
}
