import 'package:flutter/material.dart';
import 'package:http/http.dart' as http;

import '../../i18n.dart';
import '../../services/employee_service.dart';
import '../../services/settings_service.dart';

/// Loads on demand so opening an ordinary composer adds no network dependency.
class AirEmployeePicker extends StatelessWidget {
  const AirEmployeePicker({super.key, required this.settings,
    required this.value, required this.onChanged, this.httpClient, this.enabled = true});

  final SettingsService settings;
  final http.Client? httpClient;
  final Map<String, dynamic>? value;
  final ValueChanged<Map<String, dynamic>?> onChanged;
  final bool enabled;

  Future<void> _pick(BuildContext context) async {
    final result = await showDialog<Map<String, dynamic>>(
      context: context,
      builder: (_) => _EmployeePickerDialog(service: EmployeeService(settings: settings, httpClient: httpClient)),
    );
    if (result != null) onChanged(result.isEmpty ? null : result);
  }

  @override
  Widget build(BuildContext context) => ActionChip(
    key: const ValueKey('air-quick-employee'),
    avatar: const Icon(Icons.person_outline_rounded, size: 16),
    label: Text(value == null ? t('airEmpPickerLabel') : '${value!['avatar'] ?? '👤'} ${value!['name']}',
      overflow: TextOverflow.ellipsis),
    onPressed: enabled ? () => _pick(context) : null,
  );
}

class _EmployeePickerDialog extends StatefulWidget {
  const _EmployeePickerDialog({required this.service});
  final EmployeeService service;
  @override
  State<_EmployeePickerDialog> createState() => _EmployeePickerDialogState();
}

class _EmployeePickerDialogState extends State<_EmployeePickerDialog> {
  late Future<List<Map<String, dynamic>>> _load = widget.service.list();
  @override
  Widget build(BuildContext context) => AlertDialog(
    title: Text(t('airEmpPickerLabel')),
    content: SizedBox(width: 400, child: FutureBuilder(
      future: _load,
      builder: (context, snapshot) => snapshot.hasError
          ? Column(mainAxisSize: MainAxisSize.min, children: [Text('${snapshot.error}'),
              TextButton(onPressed: () => setState(() => _load = widget.service.list()), child: Text(t('airEmpRefresh')))])
          : snapshot.data == null ? const SizedBox(height: 60, child: Center(child: CircularProgressIndicator()))
          : SingleChildScrollView(child: Column(mainAxisSize: MainAxisSize.min, children: [
              ListTile(title: Text(t('airEmpPickerNone')), onTap: () => Navigator.pop(context, <String, dynamic>{})),
              for (final emp in snapshot.data!) ListTile(
                leading: Text('${emp['avatar'] ?? '👤'}'), title: Text('${emp['name']}'),
                subtitle: Text('${emp['title'] ?? ''}'), onTap: () => Navigator.pop(context, emp)),
            ])),
    )),
    actions: [TextButton(onPressed: () => Navigator.pop(context), child: Text(t('airEmpCancel')))],
  );
}
