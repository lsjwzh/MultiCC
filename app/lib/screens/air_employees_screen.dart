import 'package:flutter/material.dart';
import 'package:http/http.dart' as http;

import '../i18n.dart';
import '../services/employee_service.dart';
import '../services/settings_service.dart';
import '../theme.dart';

class AirEmployeesScreen extends StatefulWidget {
  const AirEmployeesScreen({super.key, required this.settings, this.httpClient});
  final SettingsService settings;
  final http.Client? httpClient;
  @override
  State<AirEmployeesScreen> createState() => _AirEmployeesScreenState();
}

class _AirEmployeesScreenState extends State<AirEmployeesScreen> {
  late final _service = EmployeeService(settings: widget.settings, httpClient: widget.httpClient);
  List<Map<String, dynamic>> _employees = [];
  Map<String, dynamic>? _detail;
  bool _archived = false, _busy = false;
  String? _error;

  @override
  void initState() { super.initState(); _reload(); }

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
    if (mounted) setState(() => _detail = detail);
  }

  Future<void> _change(String suffix, Map<String, dynamic> body) => _run(() async {
    final id = '${_detail!['employee']['id']}';
    await _service.request('${_service.path(id)}$suffix', method: 'POST', body: body);
    final employees = await _service.list(includeArchived: _archived);
    if (mounted) setState(() => _employees = employees);
    await _loadDetail(id);
  });

  Future<void> _edit([Map<String, dynamic>? employee]) async {
    final payload = await showDialog<Map<String, dynamic>>(
      context: context, builder: (_) => _EmployeeEditor(employee: employee),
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
      Wrap(spacing: 8, children: [TextButton.icon(onPressed: () => setState(() => _detail = null),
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
      _section(t('airEmpLocksTitle'), [
        if (locks.isEmpty) Text(t('airEmpLocksEmpty')),
        for (final lock in locks) ListTile(contentPadding: EdgeInsets.zero,
          title: Text('${lock['resourceKey']}'), subtitle: Text('${lock['taskId']}'),
          trailing: TextButton(onPressed: _busy ? null : () => _change('/locks/release', {'resourceKey': lock['resourceKey']}), child: Text(t('airEmpLockRelease')))),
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
  const _EmployeeEditor({this.employee});
  final Map<String, dynamic>? employee;
  @override
  State<_EmployeeEditor> createState() => _EmployeeEditorState();
}

class _EmployeeEditorState extends State<_EmployeeEditor> {
  final _form = GlobalKey<FormState>();
  late final _fields = <String, TextEditingController>{
    for (final key in ['name', 'avatar', 'title', 'department', 'rolePrompt'])
      key: TextEditingController(text: '${widget.employee?[key] ?? (key == 'avatar' ? '👤' : '')}'),
    'allowedSkills': TextEditingController(text: (widget.employee?['allowedSkills'] as List? ?? []).join(', ')),
    'allowedSecrets': TextEditingController(text: (widget.employee?['allowedSecrets'] as List? ?? []).join(', ')),
    'resourceLocks': TextEditingController(text: (widget.employee?['resourceLocks'] as List? ?? []).map((l) => '${l['key']}${l['holdOnWaiting'] == true ? ':hold' : ''}').join('\n')),
  };
  late String _skills = '${widget.employee?['skillsPolicy'] ?? 'all'}';
  late String _secrets = '${widget.employee?['secretsPolicy'] ?? 'inherit'}';
  @override
  void dispose() { for (final c in _fields.values) { c.dispose(); } super.dispose(); }

  void _save() {
    if (!_form.currentState!.validate()) return;
    List<String> csv(String key) => _fields[key]!.text.split(RegExp(r'[,，\n]+')).map((s) => s.trim()).where((s) => s.isNotEmpty).toList();
    final originalLocks = (widget.employee?['resourceLocks'] as List? ?? []).whereType<Map>();
    Navigator.pop(context, <String, dynamic>{
      for (final key in ['name', 'avatar', 'title', 'department', 'rolePrompt']) key: _fields[key]!.text.trim(),
      'skillsPolicy': _skills, 'allowedSkills': csv('allowedSkills'),
      'secretsPolicy': _secrets, 'allowedSecrets': csv('allowedSecrets'),
      'resourceLocks': _fields['resourceLocks']!.text.split('\n').map((s) => s.trim()).where((s) => s.isNotEmpty).map((s) {
        final hold = s.endsWith(':hold');
        final key = hold ? s.substring(0, s.length - 5).trim() : s;
        final previous = originalLocks.where((l) => l['key'] == key).firstOrNull;
        return {'key': key, 'holdOnWaiting': hold, 'ttlMinutes': previous?['ttlMinutes'] ?? 30};
      }).toList(),
      if (widget.employee != null) 'expectedVersion': widget.employee!['version'],
    });
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: Text(t(widget.employee == null ? 'airEmpNew' : 'airEmpEdit')),
    content: SizedBox(width: 480, child: SingleChildScrollView(child: Form(key: _form, child: Column(mainAxisSize: MainAxisSize.min, children: [
      for (final field in <String, String>{'name': 'airEmpName', 'avatar': 'airEmpAvatar', 'title': 'airEmpTitle', 'department': 'airEmpDept', 'rolePrompt': 'airEmpPrompt'}.entries)
        Padding(padding: const EdgeInsets.only(bottom: 12), child: TextFormField(controller: _fields[field.key],
          maxLines: field.key == 'rolePrompt' ? 4 : 1, decoration: InputDecoration(labelText: t(field.value)),
          validator: field.key == 'name' ? (value) => value?.trim().isNotEmpty == true ? null : t('airEmpName') : null)),
      DropdownButtonFormField<String>(value: _skills, decoration: InputDecoration(labelText: t('airEmpSkillsPolicy')),
        items: [DropdownMenuItem(value: 'all', child: Text(t('airEmpSkillsAll'))), DropdownMenuItem(value: 'allowlist', child: Text(t('airEmpSkillsAllow')))], onChanged: (v) => _skills = v!),
      TextFormField(controller: _fields['allowedSkills'], decoration: InputDecoration(labelText: t('airEmpAllowedSkills'))),
      DropdownButtonFormField<String>(value: _secrets, decoration: InputDecoration(labelText: t('airEmpSecretsPolicy')),
        items: [DropdownMenuItem(value: 'inherit', child: Text(t('airEmpSecretsInherit'))), DropdownMenuItem(value: 'allowlist', child: Text(t('airEmpSecretsAllow')))], onChanged: (v) => _secrets = v!),
      TextFormField(controller: _fields['allowedSecrets'], decoration: InputDecoration(labelText: t('airEmpAllowedSecrets'))),
      TextFormField(controller: _fields['resourceLocks'], maxLines: 3, decoration: InputDecoration(labelText: t('airEmpResourceLocks'))),
    ])))),
    actions: [TextButton(onPressed: () => Navigator.pop(context), child: Text(t('airEmpCancel'))),
      FilledButton(onPressed: _save, child: Text(t('airEmpSave')))],
  );
}
