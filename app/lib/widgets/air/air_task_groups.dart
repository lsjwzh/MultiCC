import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';

import '../../i18n.dart';
import '../../models/air_task_group.dart';
import '../../screens/aux_screen.dart';
import '../../services/air_service.dart';
import '../../services/air_sync_service.dart';
import '../../theme.dart';
import 'air_panels.dart';

class AirGroupButton extends StatelessWidget {
  const AirGroupButton({
    super.key,
    required this.sync,
    required this.onOpenTask,
  });

  final AirSyncService sync;
  final ValueChanged<AirTask> onOpenTask;

  @override
  Widget build(BuildContext context) => TextButton.icon(
    key: const ValueKey('air-group-board'),
    icon: const Icon(Icons.folder_copy_outlined, size: 18),
    label: Text(t('airGroupShort')),
    onPressed: () async {
      final task = await Navigator.of(context).push<AirTask>(
        MaterialPageRoute(builder: (_) => _GroupBoard(sync: sync)),
      );
      if (context.mounted && task != null) onOpenTask(task);
    },
  );
}

class _GroupBoard extends StatefulWidget {
  const _GroupBoard({required this.sync});
  final AirSyncService sync;

  @override
  State<_GroupBoard> createState() => _GroupBoardState();
}

class _GroupBoardState extends State<_GroupBoard> with WidgetsBindingObserver {
  AirService get _service => widget.sync.service;
  List<AirTaskGroup> _folders = [];
  int? _revision;
  final _deleted = <String>{};
  bool _loading = false, _loadFailed = false, _saving = false;
  Map<String, dynamic> _topics = const {'state': 'loading'};
  bool _readingTopics = false;
  Timer? _poll, _batch;
  AirTaskGroup? _selection;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _refresh();
    _poll = Timer.periodic(const Duration(seconds: 15), (_) {
      if (_visible) _refresh();
    });
  }

  bool get _visible =>
      mounted &&
      WidgetsBinding.instance.lifecycleState == AppLifecycleState.resumed &&
      ModalRoute.of(context)?.isCurrent == true;

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed && _visible) _refresh();
  }

  @override
  void dispose() {
    _poll?.cancel();
    _batch?.cancel();
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  void _refresh() {
    _readFolders();
    if (_batch == null && _topics['state'] != 'failed') _readTopics();
  }

  void _accept(Map<String, dynamic> data) {
    final revision = data['revision'] as int;
    if (revision < (_revision ?? 0)) return;
    final folders = (data['folders'] as List)
        .cast<Map<String, dynamic>>()
        .map(AirTaskGroup.fromJson)
        .toList();
    setState(() {
      _folders = folders;
      _revision = revision;
      _loadFailed = false;
    });
  }

  Future<void> _readFolders() async {
    if (_loading || _saving) return;
    _loading = true;
    try {
      final data = await _service.readTaskGroups();
      if (mounted) _accept(data);
    } catch (_) {
      if (mounted) setState(() => _loadFailed = true);
    } finally {
      _loading = false;
    }
  }

  List<Map<String, dynamic>> get _topicPresets {
    final raw = _topics['presets'];
    if (raw is List && raw.isNotEmpty) {
      return raw.whereType<Map<String, dynamic>>().toList();
    }
    return const [
      {'id': 'goal', 'name': '核心目标', 'prompt': ''},
      {'id': 'stage', 'name': '行动阶段', 'prompt': ''},
      {'id': 'priority', 'name': '主次优先级', 'prompt': ''},
      {'id': 'architecture', 'name': '系统边界', 'prompt': ''},
      {'id': 'custom', 'name': '自定义', 'prompt': ''},
    ];
  }

  String _presetLabel(String id, [String? fallback]) => switch (id) {
    'goal' => t('airTopicPresetGoal'),
    'stage' => t('airTopicPresetStage'),
    'priority' => t('airTopicPresetPriority'),
    'architecture' => t('airTopicPresetArchitecture'),
    'custom' => t('airTopicPresetCustom'),
    _ => fallback ?? id,
  };

  Future<void> _reclusterTopics({
    String? presetId,
    String? customPrompt,
  }) async {
    _batch?.cancel();
    _batch = null;
    await _readTopics(
      infer: true,
      body: {
        if (presetId != null) 'presetId': presetId,
        if (customPrompt != null) 'customPrompt': customPrompt,
        'recluster': true,
        'infer': false,
      },
    );
  }

  Future<void> _editTopicPrompt() async {
    final presets = _topicPresets;
    final config = _topics['config'] is Map<String, dynamic>
        ? _topics['config'] as Map<String, dynamic>
        : const <String, dynamic>{};
    var selectedPreset = (config['presetId'] as String?) ?? 'goal';
    if (!presets.any((p) => p['id'] == selectedPreset)) {
      selectedPreset = presets.first['id'] as String? ?? 'goal';
    }
    String promptFor(String id) {
      final preset = presets.firstWhere(
        (p) => p['id'] == id,
        orElse: () => const <String, dynamic>{},
      );
      return (preset['prompt'] as String?) ?? '';
    }

    final savedCustom = (config['customPrompt'] as String?) ?? '';
    final controller = TextEditingController(
      text: savedCustom.isNotEmpty ? savedCustom : promptFor(selectedPreset),
    );
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (context) => StatefulBuilder(
        builder: (context, setDialogState) => AlertDialog(
          title: Text(t('airTopicPromptTitle')),
          scrollable: true,
          content: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                t('airTopicPromptHint'),
                style: Theme.of(context).textTheme.bodySmall,
              ),
              const SizedBox(height: 12),
              Text(
                t('airTopicPromptTemplates'),
                style: Theme.of(context).textTheme.labelMedium,
              ),
              const SizedBox(height: 8),
              Wrap(
                spacing: 6,
                runSpacing: 6,
                children: [
                  for (final preset in presets)
                    ChoiceChip(
                      label: Text(
                        _presetLabel(
                          preset['id'] as String? ?? '',
                          preset['name'] as String?,
                        ),
                      ),
                      selected: selectedPreset == preset['id'],
                      onSelected: (_) {
                        final id = preset['id'] as String? ?? 'goal';
                        setDialogState(() {
                          selectedPreset = id;
                          controller.text = promptFor(id);
                        });
                      },
                    ),
                ],
              ),
              const SizedBox(height: 12),
              TextField(
                key: const ValueKey('air-topic-prompt-input'),
                controller: controller,
                minLines: 4,
                maxLines: 7,
                maxLength: 1200,
                decoration: InputDecoration(
                  labelText: t('airTopicPromptLabel'),
                  hintText: t('airTopicPromptPlaceholder'),
                  border: const OutlineInputBorder(),
                  alignLabelWithHint: true,
                ),
              ),
            ],
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(context, false),
              child: Text(t('cancel')),
            ),
            FilledButton(
              onPressed: () => Navigator.pop(context, true),
              child: Text(t('airTopicPromptSave')),
            ),
          ],
        ),
      ),
    );
    final textValue = controller.text.trim();
    controller.dispose();
    if (confirmed != true || !mounted) return;
    final templatePrompt = promptFor(selectedPreset).trim();
    final usePreset = selectedPreset != 'custom' && textValue == templatePrompt;
    await _reclusterTopics(
      presetId: usePreset ? selectedPreset : 'custom',
      customPrompt: usePreset ? '' : textValue,
    );
  }

  Future<void> _readTopics({
    bool infer = false,
    Map<String, dynamic>? body,
  }) async {
    if (_readingTopics) return;
    _readingTopics = true;
    try {
      final result = await (infer
          ? _service.groupTaskTopics(body: body)
          : _service.readTaskTopics());
      if (!mounted) return;
      final busy = result['state'] == 'busy';
      if (!busy) {
        // Validate before publishing a snapshot. A bad reply must never
        // interrupt rendering the personal groups or the directory list.
        final groups = (result['groups'] as List).cast<Map<String, dynamic>>();
        for (final group in groups) {
          if (group['name'] is! String ||
              !(group['ids'] as List).every((id) => id is String)) {
            throw const FormatException();
          }
        }
        if (!(result['ungrouped'] as List).every((id) => id is String)) {
          throw const FormatException();
        }
        setState(() => _topics = result);
      }
      if (busy || result['state'] == 'pending') {
        _batch = Timer(Duration(milliseconds: busy ? 3000 : 350), () {
          _batch = null;
          if (_visible) _readTopics(infer: !busy);
        });
      }
    } catch (_) {
      if (mounted) setState(() => _topics = {..._topics, 'state': 'failed'});
    } finally {
      _readingTopics = false;
    }
  }

  Future<void> _save(int expected, List<AirTaskGroup> folders) async {
    if (_saving) return;
    setState(() => _saving = true);
    var conflict = false;
    try {
      if (expected != _revision) {
        throw const AirTaskActionException('group_conflict');
      }
      final data = await _service.saveTaskGroups(expected, [
        for (final folder in folders) folder.toJson(),
      ]);
      if (mounted) _accept(data);
    } catch (e) {
      if (!mounted) return;
      conflict = e is AirTaskActionException && e.code == 'group_conflict';
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            t(conflict ? 'airGroupConflict' : 'airGroupSaveFailed'),
          ),
        ),
      );
    } finally {
      if (mounted) setState(() => _saving = false);
    }
    if (conflict && mounted) await _readFolders();
  }

  Future<void> _deleteGroup(AirTaskGroup group, int revision) async {
    if (_saving) return;
    final scope = {'name': group.name, 'n': '${group.ids.length}'};
    for (final last in [false, true]) {
      final confirmed = await showDialog<bool>(
        context: context,
        builder: (context) => AlertDialog(
          title: Text(t('airGroupDelete')),
          scrollable: true,
          content: Text(
            t(last ? 'airGroupFinalConfirm' : 'airGroupConfirm', scope),
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(context),
              child: Text(t('cancel')),
            ),
            FilledButton(
              style: FilledButton.styleFrom(backgroundColor: AppColors.danger),
              onPressed: () => Navigator.pop(context, true),
              child: Text(t(last ? 'airGroupPermanent' : 'airGroupProceed')),
            ),
          ],
        ),
      );
      if (!mounted || confirmed != true) return;
    }
    if (_saving) return;
    setState(() => _saving = true);
    final sync = widget.sync;
    String message;
    try {
      if (revision != _revision) {
        throw const AirTaskActionException('group_conflict');
      }
      final result = await _service.deleteTaskGroup(
        revision,
        group.id,
        group.ids,
      );
      final deleted = List<String>.from(result['deleted'] as List);
      final skipped = result['skipped'] as List;
      if (!mounted) return;
      _deleted.addAll(deleted);
      _accept(result);
      if (skipped.isEmpty) {
        message = t('airGroupDeleted', scope);
      } else {
        final reason = switch (skipped.first['reason']) {
          'task_busy' => 'airErrTaskBusy',
          'task_workspace_dirty' => 'airErrWorkspaceDirty',
          'task_workspace_unmerged' => 'airErrWorkspaceUnmerged',
          'task_session_shared' => 'airErrSessionShared',
          'shell_workspace_referenced' => 'airErrShellWorkspaceReferenced',
          'task_workspace_unverifiable' => 'airErrWorkspaceUnverifiable',
          'TASK_HISTORY_REFERENCED' => 'airDeleteRiskReferenced',
          'task_group_lineage' => 'airGroupLineage',
          _ => 'airGroupProtected',
        };
        message = t('airGroupSkipped', {
          'n': '${deleted.length}',
          'left': '${skipped.length}',
          'reason': t(reason),
        });
      }
    } catch (error) {
      message = t(
        error is AirTaskActionException && error.code == 'group_conflict'
            ? 'airGroupChanged'
            : 'airGroupDeleteFailed',
      );
    } finally {
      if (mounted) {
        setState(() => _saving = false);
        _refresh();
      }
      unawaited(
        sync.refresh(fresh: true).then<void>((_) {}, onError: (Object _) {}),
      );
    }
    if (mounted) {
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(SnackBar(content: Text(message)));
    }
  }

  Future<void> _edit({AirTaskGroup? folder, String? taskId}) async {
    final revision = _revision!;
    final form = GlobalKey<FormState>();
    var name = folder?.name ?? '';
    final result = await showDialog<String>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text(t(folder == null ? 'airGroupNew' : 'airGroupEdit')),
        content: Form(
          key: form,
          child: TextFormField(
            initialValue: name,
            autofocus: true,
            maxLength: 60,
            decoration: InputDecoration(
              labelText: t('airGroupName'),
              errorMaxLines: 3,
            ),
            onChanged: (value) => name = value.trim(),
            validator: (_) =>
                name.isEmpty ||
                    name.runes.length > 60 ||
                    _folders.any(
                      (f) =>
                          f.id != folder?.id &&
                          f.name.toLowerCase() == name.toLowerCase(),
                    )
                ? t('airGroupInvalid')
                : null,
          ),
        ),
        actions: [
          if (folder != null)
            TextButton(
              onPressed: () => Navigator.pop(context, 'delete'),
              child: Text(t('delete')),
            ),
          TextButton(
            onPressed: () => Navigator.pop(context),
            child: Text(t('cancel')),
          ),
          FilledButton(
            onPressed: () {
              if (form.currentState!.validate()) Navigator.pop(context, 'save');
            },
            child: Text(t('save')),
          ),
        ],
      ),
    );
    if (result == null || !mounted) return;
    if (result == 'delete') {
      await _deleteGroup(folder!, revision);
      return;
    }
    final id = folder?.id ?? 'folder:${DateTime.now().microsecondsSinceEpoch}';
    final updated = AirTaskGroup(id, name, folder?.ids ?? []);
    final next = [
      if (folder == null) updated,
      for (final f in _folders)
        if (f.id != id) f else updated,
    ];
    await _save(
      revision,
      taskId == null ? next : AirTaskGroup.move(next, taskId, id),
    );
  }

  Future<void> _move(AirTask task) async {
    final revision = _revision!;
    final target = await showModalBottomSheet<String>(
      context: context,
      useSafeArea: true,
      builder: (context) => ListView(
        shrinkWrap: true,
        children: [
          ListTile(
            title: Text(
              t('airGroupMoveTask', {'name': task.title}),
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
            ),
          ),
          for (final folder in _folders)
            ListTile(
              leading: const Icon(Icons.folder_outlined),
              title: Text(folder.name),
              selected: folder.ids.contains(task.id),
              onTap: () => Navigator.pop(context, folder.id),
            ),
          ListTile(
            leading: const Icon(Icons.create_new_folder_outlined),
            title: Text(t('airGroupNew')),
            onTap: () => Navigator.pop(context, 'new'),
          ),
          if (_folders.any((f) => f.ids.contains(task.id)))
            ListTile(
              leading: const Icon(Icons.folder_off_outlined),
              title: Text(t('airGroupRemoveTask')),
              onTap: () => Navigator.pop(context, ''),
            ),
        ],
      ),
    );
    if (target == null || !mounted) return;
    if (target == 'new') return _edit(taskId: task.id);
    await _save(revision, AirTaskGroup.move(_folders, task.id, target));
  }

  Widget _heading(String label, {Widget? action}) => Padding(
    padding: const EdgeInsets.fromLTRB(12, 16, 4, 6),
    child: Row(
      children: [
        Expanded(
          child: Text(
            label,
            style: const TextStyle(
              color: AppColors.muted,
              fontWeight: FontWeight.w600,
            ),
          ),
        ),
        if (action != null) action,
      ],
    ),
  );

  Widget _choice(
    AirTaskGroup group,
    IconData icon, {
    int? count,
    bool editable = false,
  }) => ListTile(
    key: ValueKey(group.id),
    tileColor: AppColors.panel,
    leading: Icon(icon, color: AppColors.accent),
    title: Text(group.name, maxLines: 2, overflow: TextOverflow.ellipsis),
    trailing: Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        if (count != null) Text('$count'),
        if (editable)
          IconButton(
            tooltip: t('airGroupManage', {'name': group.name}),
            icon: const Icon(Icons.more_horiz),
            onPressed: _saving ? null : () => _edit(folder: group),
          )
        else if (group.id.startsWith('topic:') && group.id != 'topic:')
          IconButton(
            tooltip: t('airGroupDeleteLabel', {'name': group.name}),
            icon: const Icon(Icons.delete_outline),
            onPressed: _saving || _revision == null || _loadFailed
                ? null
                : () => _deleteGroup(group, _revision!),
          )
        else
          const Icon(Icons.chevron_right),
      ],
    ),
    onTap: () => setState(() => _selection = group),
  );

  Widget _index(
    AirSnapshot? data,
    AirTaskGroup all,
    List<AirTaskGroup> topics,
    List<AirTaskGroup> dirs,
  ) => ListView(
    key: const PageStorageKey('air-group-index'),
    padding: const EdgeInsets.all(12),
    children: [
      _choice(all, Icons.inbox_outlined, count: data?.count('total')),
      _heading(
        t('airTopicPersonal'),
        action: TextButton.icon(
          icon: const Icon(Icons.add),
          label: Text(t('airGroupNew')),
          onPressed: _revision == null || _saving ? null : () => _edit(),
        ),
      ),
      if (_loadFailed)
        TextButton(
          onPressed: _readFolders,
          child: Text(t('airGroupLoadFailed')),
        )
      else if (_revision == null || _saving)
        const LinearProgressIndicator(),
      for (final folder in _folders)
        _choice(
          folder,
          Icons.folder_outlined,
          count: folder.ids.length,
          editable: true,
        ),
      Padding(
        padding: const EdgeInsets.all(12),
        child: Text(
          t('airGroupShared'),
          style: Theme.of(context).textTheme.bodySmall,
        ),
      ),
      _heading(
        t('airTopicHeading'),
        action: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            TextButton.icon(
              key: const ValueKey('air-topic-prompt-btn'),
              icon: const Icon(Icons.tune_outlined, size: 16),
              label: Text(t('airTopicPromptBtn')),
              style: TextButton.styleFrom(
                visualDensity: VisualDensity.compact,
                padding: const EdgeInsets.symmetric(horizontal: 8),
              ),
              onPressed: _readingTopics ? null : _editTopicPrompt,
            ),
            IconButton(
              key: const ValueKey('air-topic-recluster-btn'),
              tooltip: t('airTopicRecluster'),
              icon: const Icon(Icons.refresh, size: 18),
              visualDensity: VisualDensity.compact,
              onPressed: _readingTopics || _topics['state'] == 'disabled'
                  ? null
                  : () => _reclusterTopics(),
            ),
          ],
        ),
      ),
      if (_topics['state'] == 'loading') const LinearProgressIndicator(),
      if (_topics['state'] == 'pending')
        Text(t('airTopicProgress', {'n': '${_topics['remaining']}'})),
      if (_topics['state'] == 'failed')
        TextButton(onPressed: _readTopics, child: Text(t('airTopicRetry'))),
      if (_topics['state'] == 'disabled')
        TextButton(
          onPressed: () async {
            await Navigator.push(
              context,
              MaterialPageRoute<void>(
                builder: (_) => AuxScreen(settings: _service.settings),
              ),
            );
            if (mounted) _readTopics();
          },
          child: Text(t('airTopicConfigure')),
        ),
      for (final topic in topics)
        _choice(topic, Icons.auto_awesome_outlined, count: topic.ids.length),
      if (dirs.isNotEmpty) _heading(t('airGroupByDir')),
      for (final dir in dirs)
        _choice(
          dir,
          Icons.folder_open,
          count: data?.count('total', dir.id.substring(4)),
        ),
    ],
  );

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: widget.sync,
    builder: (context, _) {
      final data = widget.sync.snapshot;
      final topics = AirTaskGroup.topics(
        folders: _folders,
        live: data?.tasks ?? const [],
        cached: _topics,
        unassigned: t('airTopicUnassigned'),
        deleted: _deleted,
      );
      final all = AirTaskGroup('all', t('airAdminAllTasks'), const []);
      final dirs = [
        for (final dir in data?.directories ?? const <AirDirectory>[])
          AirTaskGroup('dir:${dir.id}', dir.name, const []),
      ];
      final selected = _selection;
      final current = [
        all,
        ..._folders,
        ...topics,
        ...dirs,
      ].where((g) => g.id == selected?.id).firstOrNull;
      final group = selected == null
          ? null
          : current ?? AirTaskGroup(selected.id, selected.name, const []);
      return PopScope<AirTask>(
        canPop: group == null,
        onPopInvokedWithResult: (didPop, _) {
          if (!didPop && mounted) setState(() => _selection = null);
        },
        child: Scaffold(
          appBar: AppBar(
            title: Text(group?.name ?? t('airGroupBoard')),
            leading: group == null
                ? null
                : BackButton(
                    onPressed: () => setState(() => _selection = null),
                  ),
          ),
          body: SafeArea(
            child: Center(
              child: ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 760),
                child: group != null
                    ? _GroupMembers(
                        key: ValueKey(group.id),
                        group: group,
                        sync: widget.sync,
                        onMove: _revision == null || _saving ? null : _move,
                      )
                    : _index(data, all, topics, dirs),
              ),
            ),
          ),
        ),
      );
    },
  );
}

class _GroupMembers extends StatefulWidget {
  const _GroupMembers({
    super.key,
    required this.group,
    required this.sync,
    required this.onMove,
  });
  final AirTaskGroup group;
  final AirSyncService sync;
  final ValueChanged<AirTask>? onMove;

  @override
  State<_GroupMembers> createState() => _GroupMembersState();
}

class _GroupMembersState extends State<_GroupMembers> {
  final _cached = <String, AirTask>{};
  int _request = 0, _page = 0;
  bool _loading = false, _failed = false, _more = false;
  bool get _byId =>
      widget.group.id.startsWith('folder:') ||
      widget.group.id.startsWith('topic:');

  @override
  void initState() {
    super.initState();
    _load();
  }

  @override
  void didUpdateWidget(_GroupMembers oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!listEquals(widget.group.ids, oldWidget.group.ids)) _load();
  }

  Future<void> _load() async {
    final serial = ++_request;
    final snapshot = widget.sync.snapshot;
    final service = widget.sync.service;
    final group = widget.group;
    setState(() {
      _loading = true;
      _failed = false;
    });
    try {
      if (_byId) {
        // 不能把空 ids 传给 /page（它表示全部任务），也不能只过滤最近任务快照。
        final known = {
          ..._cached.keys,
          for (final task in snapshot?.tasks ?? const <AirTask>[]) task.id,
        };
        final missing = group.ids.where((id) => !known.contains(id)).toList();
        for (var i = 0; i < missing.length; i += 50) {
          final batch = missing.skip(i).take(50).toSet();
          final page = await service.readAirPage({
            'status': 'all',
            'limit': 50,
            'ids': batch.join(','),
          });
          if (!mounted || serial != _request) return;
          _append(page, batch);
        }
      } else if (snapshot?.indexed == true) {
        final page = await service.readAirPage({
          'status': 'all',
          'limit': 50,
          'page': _page + 1,
          if (group.id.startsWith('dir:')) 'dirId': group.id.substring(4),
        });
        if (!mounted || serial != _request) return;
        _append(page, null);
        _page++;
        _more = _page < (page['pages'] as int? ?? 1);
      } else {
        for (final task in snapshot?.tasks ?? const <AirTask>[]) {
          if (group.id == 'all' || group.id == 'dir:${task.dirId}') {
            _cached[task.id] = task;
          }
        }
      }
    } catch (_) {
      if (mounted && serial == _request) _failed = true;
    } finally {
      if (mounted && serial == _request) setState(() => _loading = false);
    }
  }

  void _append(Map<String, dynamic> page, Set<String>? ids) {
    for (final row in page['tasks'] as List) {
      final task = AirTask.fromJson(row);
      if (ids == null || ids.contains(task.id)) _cached[task.id] = task;
    }
    setState(() {});
  }

  @override
  Widget build(BuildContext context) {
    final data = widget.sync.snapshot;
    final live = {
      for (final task in data?.tasks ?? const <AirTask>[]) task.id: task,
    };
    final rows = [
      for (final id in _byId ? widget.group.ids : _cached.keys)
        if ((live[id] ?? _cached[id]) case final task?) task,
    ]..sort((a, b) => b.lastMessageAt.compareTo(a.lastMessageAt));
    return ListView.builder(
      padding: const EdgeInsets.all(12),
      itemCount: rows.length + 1,
      itemBuilder: (context, index) {
        if (index == rows.length) {
          if (_loading) return const LinearProgressIndicator();
          if (_failed || _more) {
            return TextButton(
              onPressed: _load,
              child: Text(t(_failed ? 'airGroupRetry' : 'airLoadMore')),
            );
          }
          return rows.isEmpty
              ? Padding(
                  padding: const EdgeInsets.all(16),
                  child: Text(t('noTasks')),
                )
              : const SizedBox.shrink();
        }
        final task = rows[index];
        return Padding(
          padding: const EdgeInsets.only(bottom: 8),
          child: AirTaskTile(
            task: task,
            directoryName: data?.directoryOf(task.dirId)?.name ?? '',
            showTime: true,
            onTap: () => Navigator.pop(context, task),
            trailing: IconButton(
              tooltip: t('airGroupMove'),
              onPressed: widget.onMove == null
                  ? null
                  : () => widget.onMove!(task),
              icon: const Icon(Icons.drive_file_move_outline),
            ),
          ),
        );
      },
    );
  }
}
