import 'dart:async';
import 'package:flutter/material.dart';
import 'package:http/http.dart' as http;
import 'package:provider/provider.dart';

import '../i18n.dart';
import '../services/employee_service.dart';
import '../services/air_service.dart';
import '../services/settings_service.dart';
import '../providers/session_manager.dart';
import '../theme.dart';
import '../widgets/air/air_directory_task_panel.dart';
import '../widgets/air/air_panels.dart';

class AirEmployeesScreen extends StatefulWidget {
  const AirEmployeesScreen({super.key, required this.settings, this.httpClient, this.onOpenTask});
  final SettingsService settings;
  final http.Client? httpClient;
  final Future<void> Function(AirTask task)? onOpenTask;
  @override
  State<AirEmployeesScreen> createState() => _AirEmployeesScreenState();
}

class _AirEmployeesScreenState extends State<AirEmployeesScreen> {
  late final _service = EmployeeService(settings: widget.settings, httpClient: widget.httpClient);
  late final _air = AirService(settings: widget.settings, httpClient: widget.httpClient);
  List<Map<String, dynamic>> _employees = [];
  Map<String, dynamic>? _detail;
  bool _archived = false, _busy = false;
  String? _error;
  int _taskRequest = 0, _taskPage = 1, _taskPages = 1, _taskTotal = 0;
  bool _taskLoading = false;
  String? _taskError;
  List<AirTask> _tasks = [];

  @override
  void initState() { super.initState(); _reload(); }

  @override
  void dispose() { _taskRequest++; _air.close(); super.dispose(); }

  Future<void> _run(Future<void> Function() operation) async {
    if (_busy) return;
    setState(() { _busy = true; _error = null; });
    try { await operation(); } catch (error) { if (mounted) setState(() => _error = '$error'); }
    finally { if (mounted) setState(() => _busy = false); }
  }

  Future<void> _reload() => _run(() async {
    final employees = await _service.list(includeArchived: _archived);
    if (mounted) setState(() => _employees = employees);
    final id = _detail?['employee']?['id'];
    if (id != null) await _loadDetail('$id');
  });

  Future<void> _loadDetail(String id) async {
    final detail = await _service.request(_service.path(id));
    if (mounted) {
      setState(() => _detail = detail);
      unawaited(_loadTasks(id, 1));
    }
  }

  Future<void> _loadTasks(String id, int page) async {
    final version = ++_taskRequest;
    setState(() { _taskLoading = true; _taskError = null; _taskPage = page; _tasks = []; });
    try {
      final data = await _air.readAirPage({'assignee': id, 'status': 'all', 'page': page, 'limit': 20});
      final rows = data['tasks'];
      if (rows is! List || data['total'] is! int || data['page'] is! int || data['pages'] is! int) {
        throw const FormatException('Invalid task page');
      }
      if (!mounted || version != _taskRequest || _detail?['employee']?['id'] != id) return;
      setState(() {
        _tasks = rows.whereType<Map>().map((v) => AirTask.fromJson(Map<String, dynamic>.from(v))).toList();
        _taskTotal = data['total'] as int; _taskPage = data['page'] as int; _taskPages = data['pages'] as int;
      });
    } catch (error) {
      if (mounted && version == _taskRequest && _detail?['employee']?['id'] == id) setState(() => _taskError = '$error');
    } finally {
      if (mounted && version == _taskRequest && _detail?['employee']?['id'] == id) setState(() => _taskLoading = false);
    }
  }

  Future<void> _openTask(AirTask task) async {
    if (widget.onOpenTask != null) return widget.onOpenTask!(task);
    final manager = context.read<SessionManager>();
    final navigator = Navigator.of(context);
    final taskService = AirService(settings: widget.settings, httpClient: widget.httpClient);
    final opening = manager.openChatAfterLoad(title: task.title, load: () async {
      try {
        return await taskService.openTaskSession(task.id,
          cachedSession: (id) => manager.sessions.where((s) => s.id == id).firstOrNull);
      } finally { taskService.close(); }
    });
    navigator.pop();
    await opening;
  }

  Future<void> _change(String suffix, Map<String, dynamic> body) => _run(() async {
    final id = '${_detail!['employee']['id']}';
    await _service.request('${_service.path(id)}$suffix', method: 'POST', body: body);
    final employees = await _service.list(includeArchived: _archived);
    if (mounted) setState(() => _employees = employees);
    await _loadDetail(id);
  });

  Future<void> _edit([Map<String, dynamic>? employee]) async {
    List<String> clis = const [];
    List<Map<String, dynamic>> providerRoutes = const [];
    try {
      final page = await _air.readAirPage({'page': 1, 'limit': 1});
      clis = ((page['clis'] as List?) ?? const []).map((e) => '$e').toList();
      providerRoutes = await _air.providerRoutes();
    } catch (_) {}
    if (!mounted) return;
    final payload = await showDialog<Map<String, dynamic>>(
      context: context, builder: (_) => _EmployeeEditor(employee: employee, clis: clis, providerRoutes: providerRoutes),
    );
    if (payload == null) return;
    await _run(() async {
      final result = await _service.request(employee == null ? '' : _service.path('${employee['id']}'),
        method: employee == null ? 'POST' : 'PATCH', body: payload);
      final employees = await _service.list(includeArchived: _archived);
      if (mounted) setState(() => _employees = employees);
      await _loadDetail('${result['employee']['id']}');
    });
  }

  Future<void> _addMemory() async {
    final controller = TextEditingController();
    final text = await showDialog<String>(context: context, builder: (context) => AlertDialog(
      title: Text(t('airEmpMemoryAdd')),
      content: TextField(controller: controller, autofocus: true, maxLines: 4,
        decoration: InputDecoration(hintText: t('airEmpMemoryPlaceholder'))),
      actions: [TextButton(onPressed: () => Navigator.pop(context), child: Text(t('airEmpCancel'))),
        FilledButton(onPressed: () => Navigator.pop(context, controller.text.trim()), child: Text(t('airEmpSave')))],
    ));
    // Dialog route finishes its closing animation before disposing text state.
    await Future<void>.delayed(const Duration(milliseconds: 300));
    controller.dispose();
    if (text?.isNotEmpty == true && mounted) await _change('/memory/action', {'action': 'add', 'content': text});
  }

  Future<void> _releaseLock(Map lock) async {
    if (lock['migrationProtected'] == true) {
      final confirmed = await showDialog<bool>(context: context, builder: (dialog) => AlertDialog(
        content: Text(t('airEmpLegacyLockConfirm')),
        actions: [TextButton(onPressed: () => Navigator.pop(dialog, false), child: Text(t('airEmpCancel'))),
          FilledButton(onPressed: () => Navigator.pop(dialog, true), child: Text(t('airEmpLockRelease')))],
      ));
      if (confirmed != true || !mounted) return;
    }
    await _change('/locks/release', {'resourceKey': lock['resourceKey']});
  }

  Widget _section(String title, List<Widget> children) => Card(child: Padding(
    padding: const EdgeInsets.all(16), child: Column(crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [Text(title, style: Theme.of(context).textTheme.titleMedium), const SizedBox(height: 8), ...children])));

  List<Widget> _details() {
    final detail = _detail!;
    final employee = Map<String, dynamic>.from(detail['employee']);
    final suggestions = (detail['suggestions'] as List? ?? []).whereType<Map>().where((s) => s['status'] == 'pending').toList();
    final memory = (detail['memory']?['entries'] as List? ?? []);
    final locks = (detail['activeLeases'] as List? ?? []).whereType<Map>();
    return [
      Wrap(spacing: 8, children: [TextButton.icon(onPressed: () => setState(() { _taskRequest++; _detail = null; }),
        icon: const Icon(Icons.arrow_back), label: Text(t('airEmpBack'))),
        TextButton(onPressed: _busy ? null : () => _edit(employee), child: Text(t('airEmpEdit'))),
        TextButton(onPressed: _busy ? null : () => _change(employee['archivedAt'] != null ? '/restore' : '/archive', {}),
          child: Text(t(employee['archivedAt'] != null ? 'airEmpRestore' : 'airEmpArchive')))]),
      _section('${employee['avatar'] ?? '👤'} ${employee['name']}', [
        Text([employee['title'], employee['department']].where((v) => v != null && '$v'.isNotEmpty).join(' · ')),
        if ('${employee['rolePrompt'] ?? ''}'.isNotEmpty) Padding(padding: const EdgeInsets.only(top: 8), child: SelectableText('${employee['rolePrompt']}')),
      ]),
      _section('${t('airEmpSuggestionsTitle')} (${suggestions.length})', [
        if (suggestions.isEmpty) Text(t('airEmpSuggestionsEmpty')),
        for (final suggestion in suggestions) ListTile(contentPadding: EdgeInsets.zero,
          title: Text('${suggestion['content']}'), subtitle: Wrap(spacing: 8, children: [
            TextButton(onPressed: _busy ? null : () => _change('/suggestions/${Uri.encodeComponent('${suggestion['id']}')}/accept', {}), child: Text(t('airEmpSuggestionAccept'))),
            TextButton(onPressed: _busy ? null : () => _change('/suggestions/${Uri.encodeComponent('${suggestion['id']}')}/dismiss', {}), child: Text(t('airEmpSuggestionDismiss'))),
          ])),
      ]),
      _section('${t('airEmpMemoryTitle')} (${memory.length})', [
        if (memory.isEmpty) Text(t('airEmpMemoryEmpty')),
        for (final entry in memory) ListTile(contentPadding: EdgeInsets.zero, title: Text('$entry'),
          trailing: IconButton(tooltip: t('airEmpMemoryRemove'), icon: const Icon(Icons.close),
            onPressed: _busy ? null : () => _change('/memory/action', {'action': 'remove', 'oldText': entry}))),
        TextButton.icon(onPressed: _busy ? null : _addMemory, icon: const Icon(Icons.add), label: Text(t('airEmpMemoryAdd'))),
      ]),
      if (locks.isNotEmpty) _section(t('airEmpLocksTitle'), [
        for (final lock in locks) ListTile(contentPadding: EdgeInsets.zero,
          title: Text('${lock['resourceKey']}'), subtitle: Text('${lock['taskId']}${lock['migrationProtected'] == true ? '\n${t('airEmpLegacyLockWarning')}' : ''}'),
          trailing: TextButton(onPressed: _busy ? null : () => _releaseLock(lock), child: Text(t('airEmpLockRelease')))),
      ]),
      _section('${t('airEmpTasksTitle')}${!_taskLoading && _taskError == null ? ' ($_taskTotal)' : ''}', [
        if (_taskLoading) Text(t('loading'))
        else if (_taskError != null) ...[
          Text(t('airAdminLoadFailed', {'message': _taskError!})),
          TextButton(onPressed: () => _loadTasks('${employee['id']}', _taskPage), child: Text(t('retry'))),
        ] else if (_tasks.isEmpty) Text(t('airEmpTasksEmpty'))
        else ..._tasks.map((task) => AirTaskTile(task: task, onTap: () => _openTask(task))),
        if (!_taskLoading && _taskError == null && _taskPages > 1)
          AirTaskPagerBar(page: _taskPage, pageCount: _taskPages,
            keyPrefix: 'air-employee-tasks', onPage: (page) => _loadTasks('${employee['id']}', page)),
      ]),
    ];
  }

  @override
  Widget build(BuildContext context) => Scaffold(
    backgroundColor: AppColors.bg,
    appBar: AppBar(title: Text(t('airEmployees')), actions: [
      IconButton(tooltip: t('airEmpRefresh'), onPressed: _busy ? null : _reload, icon: const Icon(Icons.refresh)),
      IconButton(tooltip: t('airEmpNew'), onPressed: _busy ? null : () => _edit(), icon: const Icon(Icons.person_add_alt_1)),
    ]),
    body: Column(children: [if (_busy) const LinearProgressIndicator(),
      if (_error != null) MaterialBanner(content: Text(_error!), actions: [TextButton(onPressed: () => setState(() => _error = null), child: Text(t('airEmpCancel')))]),
      Expanded(child: ListView(padding: const EdgeInsets.all(16), children: _detail != null ? _details() : [
        SwitchListTile(title: Text(t('airEmpShowArchived')), value: _archived, onChanged: _busy ? null : (value) { setState(() => _archived = value); _reload(); }),
        if (_employees.isEmpty && !_busy) Padding(padding: const EdgeInsets.all(24), child: Text(t('airEmpEmpty'))),
        for (final employee in _employees) Card(child: ListTile(
          leading: Text('${employee['avatar'] ?? '👤'}', style: const TextStyle(fontSize: 24)),
          title: Text('${employee['name']}'), subtitle: Text('${employee['title'] ?? ''}${employee['archivedAt'] != null ? ' · ${t('airEmpArchive')}' : ''}'),
          trailing: const Icon(Icons.chevron_right), onTap: _busy ? null : () => _run(() => _loadDetail('${employee['id']}')))),
      ])),
    ]),
  );
}

class _EmployeeEditor extends StatefulWidget {
  const _EmployeeEditor({this.employee, this.clis = const [], this.providerRoutes = const []});
  final Map<String, dynamic>? employee;
  final List<String> clis;
  // 线路目录（[{id, appType, name}]）；为空（拉取失败或无线路）时下拉只剩智能选线与存档值。
  final List<Map<String, dynamic>> providerRoutes;
  @override
  State<_EmployeeEditor> createState() => _EmployeeEditorState();
}

class _EmployeeEditorState extends State<_EmployeeEditor> {
  final _form = GlobalKey<FormState>();
  late final _fields = <String, TextEditingController>{
    for (final key in ['name', 'avatar', 'title', 'department', 'rolePrompt'])
      key: TextEditingController(text: '${widget.employee?[key] ?? (key == 'avatar' ? '👤' : '')}'),
    'allowedSkills': TextEditingController(text: (widget.employee?['allowedSkills'] as List? ?? []).join(', ')),
  };
  Map<String, dynamic> get _storedRuntime => widget.employee?['runtime'] is Map
      ? Map<String, dynamic>.from(widget.employee!['runtime'] as Map)
      : <String, dynamic>{};
  late String _skills = '${widget.employee?['skillsPolicy'] ?? 'all'}';
  late String _runtimeCli = _storedRuntime['cli'] is String ? _storedRuntime['cli'] as String : '';
  late String _runtimeProvider = _storedRuntime['provider'] is String ? _storedRuntime['provider'] as String : '';
  @override
  void dispose() { for (final c in _fields.values) { c.dispose(); } super.dispose(); }

  void _save() {
    if (!_form.currentState!.validate()) return;
    List<String> csv(String key) => _fields[key]!.text.split(RegExp(r'[,，\n]+')).map((s) => s.trim()).where((s) => s.isNotEmpty).toList();
    // runtime 为「原子偏好」：以 CLI 为键，provider 是它的从属字段（与 Web 端一致）。
    // CLI 为空时不传 runtime，后端保留存档值。
    final runtime = _buildRuntime();
    Navigator.pop(context, <String, dynamic>{
      for (final key in ['name', 'avatar', 'title', 'department', 'rolePrompt']) key: _fields[key]!.text.trim(),
      'skillsPolicy': _skills, 'allowedSkills': csv('allowedSkills'),
      if (runtime != null) 'runtime': runtime,
      if (widget.employee != null) 'expectedVersion': widget.employee!['version'],
    });
  }

  Widget _providerField() {
    // 与 Web 端一致：首项「智能选线」（空值），其余按所选 CLI 的族过滤目录线路；
    // 存档线路不在目录时并入选项以便保留。
    final cli = _runtimeCli;
    final ids = <String>{''};
    if (_runtimeProvider.isNotEmpty) ids.add(_runtimeProvider);
    for (final p in widget.providerRoutes) {
      final appType = '${p['appType'] ?? ''}';
      final id = '${p['id'] ?? ''}';
      if (id.isEmpty) continue;
      if (cli.isNotEmpty && appType != cli && !cli.startsWith('$appType-')) continue;
      ids.add(id);
    }
    final value = ids.contains(_runtimeProvider) ? _runtimeProvider : (cli == (_storedRuntime['cli'] ?? '') ? '' : '');
    return Padding(
      padding: const EdgeInsets.only(bottom: 12),
      child: DropdownButtonFormField<String>(
        isExpanded: true,
        value: value,
        decoration: InputDecoration(labelText: t('airEmpRuntimeProvider')),
        items: [
          DropdownMenuItem(value: '', child: Text(t('airEmpRuntimeSmart'))),
          for (final id in ids.where((id) => id.isNotEmpty))
            DropdownMenuItem(value: id, child: Text(id)),
        ],
        onChanged: (v) => setState(() => _runtimeProvider = v ?? ''),
      ),
    );
  }

  Map<String, dynamic>? _buildRuntime() {
    final stored = _storedRuntime;
    final storedCli = stored['cli'] is String ? stored['cli'] as String : '';
    final cli = _runtimeCli.trim();
    if (cli.isEmpty) return null;
    final runtime = <String, dynamic>{'cli': cli};
    if (cli == storedCli) {
      // 同 CLI：保留表单里没有的存档键（providerSelection/subagent 等），不静默丢失。
      stored.forEach((key, value) => runtime.putIfAbsent(key, () => value));
    } else {
      // 跨 CLI 只保留与具体 CLI 无关的偏好。
      for (final key in ['preferSubtasks', 'unattendedDefault', 'unattendedMaxMinutes']) {
        if (stored.containsKey(key)) runtime[key] = stored[key];
      }
    }
    if (_runtimeProvider.trim().isNotEmpty) runtime['provider'] = _runtimeProvider.trim();
    return runtime;
  }

  Widget _field(String key, String label, {int lines = 1}) => Padding(
    padding: const EdgeInsets.only(bottom: 12),
    child: TextFormField(
      controller: _fields[key],
      maxLines: lines,
      decoration: InputDecoration(labelText: t(label)),
      validator: key == 'name' ? (value) => value?.trim().isNotEmpty == true ? null : t('airEmpName') : null,
    ),
  );

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: Text(t(widget.employee == null ? 'airEmpNew' : 'airEmpEdit')),
    content: SizedBox(
      width: 480,
      child: SingleChildScrollView(
        child: Form(
          key: _form,
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            _field('name', 'airEmpName'),
            _field('rolePrompt', 'airEmpPrompt', lines: 4),
            Padding(
              padding: const EdgeInsets.only(bottom: 12),
              child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Expanded(
                  child: DropdownButtonFormField<String>(
                    isExpanded: true,
                    // 存档里的 CLI 不在当前可选列表时也要能显示（与 Web 端把 storedCli 并入选项一致）。
                    value: {'' , ...widget.clis, _runtimeCli}.contains(_runtimeCli) ? _runtimeCli : null,
                    decoration: InputDecoration(labelText: t('airEmpRuntimeCli')),
                    items: [
                      DropdownMenuItem(value: '', child: Text(t('airEmpRuntimeNone'))),
                      for (final cli in {...widget.clis, if (_runtimeCli.isNotEmpty) _runtimeCli})
                        DropdownMenuItem(value: cli, child: Text(cli)),
                    ],
                    onChanged: (value) => setState(() {
                      _runtimeCli = value ?? '';
                      // 原子性：换 CLI 不带旧线路（与 Web 端一致）。
                      if (_runtimeCli != (_storedRuntime['cli'] ?? '')) _runtimeProvider = '';
                    }),
                  ),
                ),
                const SizedBox(width: 12),
                Expanded(child: _providerField()),
              ]),
            ),
            ExpansionTile(
              title: Text(t('airEmpMoreSettings')),
              tilePadding: EdgeInsets.zero,
              expandedCrossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                _field('avatar', 'airEmpAvatar'),
                _field('title', 'airEmpTitle'),
                _field('department', 'airEmpDept'),
                DropdownButtonFormField<String>(
                  value: _skills,
                  decoration: InputDecoration(labelText: t('airEmpSkillsPolicy')),
                  items: [
                    DropdownMenuItem(value: 'all', child: Text(t('airEmpSkillsAll'))),
                    DropdownMenuItem(value: 'allowlist', child: Text(t('airEmpSkillsAllow'))),
                  ],
                  onChanged: (value) => setState(() => _skills = value!),
                ),
                if (_skills == 'allowlist') ...[
                  const SizedBox(height: 12),
                  _field('allowedSkills', 'airEmpAllowedSkills'),
                  Text(t('airEmpSkillsPolicyHint'), style: Theme.of(context).textTheme.bodySmall),
                ],
              ],
            ),
          ]),
        ),
      ),
    ),
    actions: [TextButton(onPressed: () => Navigator.pop(context), child: Text(t('airEmpCancel'))),
      FilledButton(onPressed: _save, child: Text(t('airEmpSave')))],
  );
}
